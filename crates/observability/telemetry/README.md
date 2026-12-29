# [TELEMETRY]

`zirbana-telemetry` stores OpenTelemetry metrics, logs and traces in one SQLite file. A program records its own signals there, or receives those of other programs over OTLP. It can query them, and send them on to a collector.

It instruments nothing. Signals come from an OpenTelemetry SDK, from the output of a program or from records you make yourself. One file holds the history of one computer.

It needs a nightly Rust toolchain and a Tokio runtime. [Observability](../../../docs/design/observability.md) describes what the `zirbana` commands do with it.

## [01]-[USE]

```toml
[dependencies]
jiff = "1"
zirbana-telemetry = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["export", "storage"] }
```

This function records one measurement for a collector, sends everything that collector has not received and reads the last hour back.

```rust
use std::error::Error;
use std::path::Path;

use jiff::Timestamp;
use zirbana_telemetry::export::{Destination, Destinations};
use zirbana_telemetry::metrics::{Instrument, Series, metrics, number};
use zirbana_telemetry::signals::resource_metrics;
use zirbana_telemetry::storage::{Query, SeriesFilter};
use zirbana_telemetry::{Batch, OtlpExporter, ServiceIdentity, TelemetryStore};

pub async fn report_queue(depth: u64) -> Result<(), Box<dyn Error>> {
    let store = TelemetryStore::new(Path::new("observations.sqlite3"));
    let now = Timestamp::now();
    let series = Series { time: now, start: None, name: "queue.depth", unit: "{job}", instrument: Instrument::Gauge };
    let service = ServiceIdentity::new("shop", "production", "orders");
    let batch = Batch::from_iter([resource_metrics(service.attributes(), metrics([series.point(number(depth), [])]))]);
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

    let filter = SeriesFilter { metric: Some("queue.depth".to_owned()), step: Some("5m".parse()?) };
    for series in store.read(&Query::from(filter), now).await?.records {
        println!("{series}");
    }
    Ok(())
}
```

`signals` alone is on by default. It holds the batches and their conversions, and every other feature includes it. Without it, the package is `Protocol`, the names of the OTLP protocols, and `schema` describes them as JSON Schema.

| [INDEX] | [FEATURE]    | [ADDS]                                                                  |
| :-----: | :----------- | :---------------------------------------------------------------------- |
|  [01]   | `storage`    | `TelemetryStore` with its queries                                       |
|  [02]   | `export`     | `OtlpExporter`, and with `storage` also `TelemetryStore::deliver`       |
|  [03]   | `receive`    | `OtlpReceiver`, a server for OTLP and queries. Includes both above      |
|  [04]   | `viewer`     | Page that shows the store at `/` of the receiver. Includes `receive`    |
|  [05]   | `prometheus` | `prometheus::Scraper`, which reads Prometheus and OpenMetrics endpoints |

## [02]-[ORIGIN]

`ServiceIdentity` names what a record comes from. `attributes` writes it as resource attributes, `resource_attributes` turns those into the text of `OTEL_RESOURCE_ATTRIBUTES`, and every query selects by the same fields.

| [INDEX] | [FIELD]       | [ATTRIBUTE]                   | [NAMES]                                    |
| :-----: | :------------ | :---------------------------- | :----------------------------------------- |
|  [01]   | `namespace`   | `service.namespace`           | Group of services, such as one backend     |
|  [02]   | `environment` | `deployment.environment.name` | Environment                                |
|  [03]   | `checkout`    | `zirbana.checkout`            | Working copy the sources come from         |
|  [04]   | `session`     | `session.id`                  | Run of a development environment           |
|  [05]   | `name`        | `service.name`                | Service or app                             |
|  [06]   | `process`     | `zirbana.process`             | Process of the app, such as `web`          |
|  [07]   | `container`   | `container.name`              | Container                                  |
|  [08]   | `instance`    | `service.instance.id`         | Running instance                           |
|  [09]   | `host`        | `host.name`                   | Machine                                    |
|  [10]   | `version`     | `service.version`             | Version                                    |
|  [11]   | `deployment`  | `deployment.id`               | Release, or revision of the edited sources |

OpenTelemetry has no attribute for a working copy or a declared process, so these are our own.

Programs without an exporter can still be read. `output_record` makes a log record of a line they print. When the line is a JSON object, the record takes its message, severity, trace, span and exception from it, under the names that pino, structlog, `tracing`, Serilog and the .NET console formatter use. Any other line is its own body, with the severity it begins with.

`record_journal` stores a line that states no severity as an error when it comes from `stderr`, and as information when it comes from `stdout`. The lines of a stack trace that Python, Node, .NET or Rust prints become one record when they come in one call. It names the exception, its message and the frame in the app's own code. A trace whose lines come in separate calls is split, so collect lines for a moment before you store them.

## [03]-[QUERIES]

A `Query` selects an origin, a route and a period, and its filter picks the report. `TelemetryStore::read` returns a `Page` of the records.

| [INDEX] | [FILTER]        | [RECORDS]                                                          |
| :-----: | :-------------- | :----------------------------------------------------------------- |
|  [01]   | `BatchFilter`   | Metrics, logs and spans as they were sent                          |
|  [02]   | `ErrorFilter`   | Exceptions and failed spans, grouped by service, process and place |
|  [03]   | `TraceFilter`   | Traces with their spans in call order                              |
|  [04]   | `ServiceFilter` | Request durations from spans                                       |
|  [05]   | `RouteFilter`   | Request durations from the histograms of the ingress proxy         |
|  [06]   | `SeriesFilter`  | Metrics over time                                                  |

This function follows the failures of one session and prints the trace of each, down to the exception. It needs one more dependency.

```toml
[dependencies]
futures = "0.3"
```

```rust
use std::error::Error;
use std::pin::pin;

use futures::StreamExt;
use jiff::Timestamp;
use zirbana_telemetry::storage::{ErrorFilter, Query, TraceFilter};
use zirbana_telemetry::{ServiceIdentity, TelemetryStore};

pub async fn watch_failures(store: &TelemetryStore, session: String) -> Result<(), Box<dyn Error>> {
    let origin = ServiceIdentity { session: Some(session), ..ServiceIdentity::default() };
    let mut failures = pin!(store.follow(Query { origin, ..Query::from(ErrorFilter::default()) }));
    while let Some(page) = failures.next().await {
        for failure in page?.records {
            println!("{failure}");
            if let Some(trace) = &failure.latest_trace {
                let query = Query::from(TraceFilter { trace: Some(trace.parse()?) });
                println!("{}", store.read(&query, Timestamp::now()).await?);
            }
        }
    }
    Ok(())
}
```

- Queries cover the hour before `now` unless you state `since` and `until`. One that names a trace or a position covers all time
- Each returns at most 100 records unless you set `limit`. `Page::omitted` counts the rest
- For batches, `Page::omitted` is the sequence to continue from with `BatchFilter::before`
- `follow` yields the current page, then a page each time records arrive that match
- What this store or a clone of it writes is reported at once, and what other processes write within a second
- `Page::after` is the position of a page. Give it to `Query::after` to read or follow what arrived later, whatever time the records state
- `trace` takes a trace ID, or a UUID such as the one of a release

A `Trace` lists its spans depth first, each with its depth, service, timing, failure and attributes. The exceptions and log records of a span stand in its `events` by time. `Trace::events` has those whose span the store does not hold. The filter selects traces, so a trace also shows its spans in other services.

Set `origin.deployment` and the filter's `baseline` to compare 2 releases or edits. Requests report both timings and the change. Errors report how often the baseline had the same exception, and 0 marks a new one. Exceptions of different checkouts stay apart.

When spans share a start time, trace and span ID within a namespace, environment and checkout, reports use the copy received last. Series and ingress timings use the same rule for repeated measurements at one timestamp. Batch sequence breaks ties and determines the order of raw pages, even when an older batch arrives from another store. A request span can supply its route and server address. Missing values come from its resource.

`RouteFilter` reads `route.request.duration` histograms by host name, path, method and deployment. When a group predates the query, its first sample establishes the starting counts. A start time between readings or a decrease in any cumulative bucket marks a reset. Correcting a start time before both readings preserves the measured increase. The report counts HTTP 5xx responses as failures and estimates percentiles by interpolation within buckets. In the last, open bucket it reports the largest finite boundary.

## [04]-[STORE]

`record` returns after the batch and its deliveries are on disk. `record_journal` stores the entries a program reads from a journal and their last position in one transaction. After a restart the program resumes from `position`. When it reads the entry at that position again, everything up to it is skipped. Positions are opaque, so give each entry its own and keep one ordered reader per journal. When entries exceed the size limit together, they are stored in parts. For one that exceeds it alone, the caller supplies a record that takes its place.

- By default each batch expires 7 days after the `received` time you pass, even when a receiver is offline
- Recording the same batch and ID again locally extends retention. Records without a timestamp keep the first receipt time
- `retain` changes a signal's age for every program that uses the file
- `apply_retention` sets age, optional size and export backlog limits per signal. Expiration removes the oldest batches first
- Batches larger than the size limit fail with `StoreError::Oversized`
- `Retention::backlog` defaults to 256 MiB per signal and destination. Full queues drop the oldest deliveries, retaining batches until expiry
- Both size limits count compressed payload bytes. Destinations share a batch on disk. Allow additional space for indexes and the SQLite journal
- Writes, deliveries and `expire` enforce retention. A running receiver also expires batches between writes
- Without an `identity`, a repeated `record` stores a second copy. With one, the same content is stored once, and other content replaces it
- Processes on one computer can share the file. A write that waits for more than 5 seconds fails
- Use one package version across processes sharing the file
- Schema changes copy rows by column name. Unmapped populated columns or constraint conflicts leave the original file intact

## [05]-[EXPORT]

`record` takes the names of the destinations that are to get the batch. You choose these names. `deliver` sends one destination what it has not received yet. Nothing is sent between your calls, so call it on a schedule or after each `record`. An `OtlpReceiver` calls it for you.

`deliver` claims one pending batch at a time per signal and sends up to 128 per signal in parallel with the other signals. Another sender can resume an interrupted delivery once its timeout and a five-second grace period pass. Inspect `pending`, `failures` and `refused` even when the call succeeds. A receiver can accept a batch after the queue has evicted it or another sender has claimed it. The report counts that acceptance and records the lost claim in `failures`.

| [INDEX] | [ANSWER]                                                               | [BATCH]                                 |
| :-----: | :--------------------------------------------------------------------- | :-------------------------------------- |
|  [01]   | Accepted in part                                                       | `refused` counts the lost records       |
|  [02]   | HTTP 408, 429, 502, 503, 504                                           | Waits until the receiver allows a retry |
|  [03]   | Other HTTP errors, including 401 and 500                               | In `refused`, never sent again          |
|  [04]   | Permanent gRPC errors and `RESOURCE_EXHAUSTED` without a time to retry | In `refused`, never sent again          |
|  [05]   | Request or answer over its limit, 64 MiB and 4 MiB by default          | In `refused`, never sent again          |
|  [06]   | No answer within 10 seconds by default, or a network outage            | In `failures`, waits for the next call  |

- Only this one call names a refused batch, so log it. The store owes it to that destination no longer
- `Destinations::identify_batches` sends a batch identity so `OtlpReceiver` keeps one copy when a sender retries after a lost reply
- Call `abandon` to cancel deliveries for a retired destination

Read `QueueQuery` for the state of the queues: pending batches and bytes, the oldest pending receipt, the last attempt, next availability, failure and cumulative dropped and refused batch counts by destination and signal.

When a shared store moves, `replicate` keeps existing deliveries and fills the remaining backlog with the newest retained batches. Use `identify_batches` with `OtlpReceiver` to recognize copies. The receiver compares source receipt times so an older copy cannot replace a newer batch with the same identity. Live batches age from first receipt at the receiver. Historical copies keep their original receipt time, expire against the receiver's clock and skip onward delivery.

When a collector becomes the shared receiver, call `replicate` with `None` before accepting batches. This retires receipts for deliveries to the former receiver. If that receiver still owes an export, the new receiver can take it over even when it already holds the batch. Receipts for completed external exports survive restarts and changes of receiver while the batch remains in the store.

`OtlpExporter::new` uses endpoints and headers from `Destinations` first, then the `OTEL_EXPORTER_OTLP` environment variables. Variables also set compression, certificates and timeout. `Destinations::variables` returns the endpoints, protocols and headers as such variables for another program, with the header values in plain text. `OtlpExporter::send` works without a store and keeps no copy. `DeliveryError::disposition` says whether to drop the batch, send it again or wait for a change.

## [06]-[RECEIVER]

This server stores what other programs send, and passes it on to the destinations you name. It needs the feature `receive`, which includes `export` and `storage`.

```toml
[dependencies]
tokio = { version = "1", features = ["net"] }
zirbana-telemetry = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["receive"] }
```

```rust
use std::error::Error;
use std::path::Path;

use tokio::net::TcpListener;
use zirbana_telemetry::export::{Destination, Destinations};
use zirbana_telemetry::receive::{Limits, OtlpReceiver};
use zirbana_telemetry::{OtlpExporter, TelemetryStore};

pub async fn collect(shutdown: impl Future<Output = ()> + Send + 'static) -> Result<(), Box<dyn Error>> {
    let store = TelemetryStore::new(Path::new("observations.sqlite3"));
    let listener = TcpListener::bind(("127.0.0.1", OtlpReceiver::PORT.get())).await?;
    let destination = Destination { endpoint: "https://otlp.example.com".parse()?, protocol: None };
    let exporter = OtlpExporter::new(&Destinations::from(destination), std::env::vars_os())?;
    OtlpReceiver::new(store, Limits::default(), [("collector".to_owned(), exporter)]).serve(listener, shutdown).await?;
    Ok(())
}
```

One port accepts OTLP over HTTP and gRPC, and answers queries at `/query/<kind>`. It has no login and no TLS, so whoever reaches the address can read and write the store. For another address than loopback, put `OtlpReceiver::router` behind a login in your own `axum` server.

`receive::fetch` puts a query or a `QueueQuery` to a receiver by its URL and returns what `TelemetryStore::read` returns there. `Limits` bound the time and the size of the response. Over HTTP, the fields of the query are its parameters, and a report refuses a parameter it does not have. `route` is an HTTP path such as `/orders`, or a host and path such as `api.example.org/orders`.

A request for `text/event-stream` follows the query. Each event holds a page and its position as the event ID, so an `EventSource` resumes where it stopped. The streams end when the receiver shuts down.

Bind the listener before you serve, and `local_addr` tells its address. `Destinations::from` with the URL that reaches it, then `variables`, gives the settings with which another program sends its signals there.

With `viewer`, the page at `/` follows failures, traces, logs and requests, grouped by checkout, session and process. `/?trace=<id>` opens one trace as a timeline with its exceptions and logs.

Each new batch is stored as owed to every destination, or to none when you pass `[]`. While `serve` runs, it calls `deliver` independently for each destination. It drains a healthy queue immediately and polls idle or failing destinations every `Limits::delivery_interval`, 5 seconds by default. Refused batches and failures go to `tracing`. `serve` rejects a destination that points to its own address by IP or `localhost`. A different name for the same address can create a loop.

`serve` runs forwarding until open connections end. With `router`, await `OtlpReceiver::forward(shutdown)` beside your server. Both stop claiming deliveries on shutdown and allow up to `Limits::timeout` for active deliveries and expiry to finish. Dropping either future interrupts that wait. Unsettled batches stay in the store until expiry or the next `serve` or `deliver` with the same name. A batch interrupted in transit can arrive twice.

Senders get a success once their batch is stored. They can lose records when the receiver refuses data or accepts only part of it.
- Records that cannot be read are left out, and the answer tells the sender how many and why
- They drop a malformed batch, one over 64 MiB and one in another format. `Limits` changes the size
- They send it again after HTTP 503, when it took over 10 seconds or the write failed, as on a full disk
- Repeating a batch without its identity after a lost answer leaves both copies in the store
- `tracing` reports failed writes. `/metrics` counts receiving refusals by reason
- `/metrics` also reports pending batches and bytes, dropped deliveries and export refusals per signal and destination
- After `shutdown`, `serve` stores each batch that arrived whole and returns

## [07]-[LIMITS_OF_QUERIES]

- Steps without a measurement have no sample, and the store cannot tell why one is missing
- Each series sample gives its original time and its age when queried
- `StoredSeries::subject` keeps the metric name, unit and instrument
- When a point and its resource share a label, the point label takes the prefix `point.`
- Labels that conflict with a metric field or a prefixed label take `resource.` or `point.` according to their source
- `ServiceFilter` counts the spans in the store. When an app samples its traces, it counts the sample
- `Scraper::scrape` reads an endpoint without a retry, and a loopback address without the proxy of the environment
- Series that OTLP cannot hold are left out and named in `Scrape::refused`
- `Scrape::attributed` puts all series under the identity you give
- Labels `job` and `instance` that say something else than this identity stay as `prometheus.job` and `prometheus.instance`
- `prometheus::parse` reads a Prometheus or OpenMetrics text response from another transport
- It prefers protobuf, which alone has native histograms. When it cannot read a family of that answer, it asks once for text in the time left
- Text states native histograms as count and sum, with classic buckets if the endpoint has any
- Without a text answer, it returns the protobuf one, with what it lost in `Scrape::refused`
