# [TELEMETRY]

`zirbana-telemetry` receives, scrapes, stores and forwards OpenTelemetry metrics, logs and traces. Each part works without the others:
- `OtlpExporter` sends batches to collectors
- `OtlpReceiver` takes batches over OTLP and hands them to your code
- `prometheus::Scraper` reads Prometheus and OpenMetrics endpoints into OTLP
- `TelemetryStore` keeps batches in one SQLite file and answers queries about them
- `TelemetryServer` puts the receiver before a store, with queries, a dashboard and onward delivery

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
use zirbana_telemetry::metrics::{Instrument, metrics};
use zirbana_telemetry::storage::{Query, SeriesFilter};
use zirbana_telemetry::{Batch, OtlpExporter, ServiceIdentity, TelemetryStore};

pub async fn report_queue(depth: u64) -> Result<(), Box<dyn Error>> {
    let store = TelemetryStore::new(Path::new("observations.sqlite3")).with_destinations(["collector"]);
    let now = Timestamp::now();
    let waiting = metrics(now, None, [Instrument::Gauge.integer("queue.depth", "{job}", depth)]);
    let batch = Batch::new(ServiceIdentity::new("shop", "production", "orders").attributes(), waiting);
    store.record(&batch, now, None).await?;

    let destination = Destination { endpoint: "https://otlp.example.com".parse()?, protocol: None };
    let exporter = OtlpExporter::new(&Destinations::from(destination), std::env::vars_os())?;
    let export = store.deliver(&exporter, "collector", now).await?;
    for refused in &export.refused {
        eprintln!("lost {} records of batch {}: {}", refused.records, refused.sequence, refused.reason);
    }
    for (signal, error) in &export.failures {
        eprintln!("{signal} wait: {error}");
    }

    let filter = SeriesFilter { metric: Some("queue.depth".to_owned()), step: Some("5m".parse()?) };
    for series in store.read(&Query::from(filter), now).await?.records {
        println!("{series}");
    }
    Ok(())
}
```

`signals` alone is on by default. It holds the batches and their conversions, and every other feature includes it. Without it, the package is `Protocol`, the names of the OTLP protocols, `metrics::Measurement`, one number of a metric with its attributes, and `Traffic`: how many requests succeeded, failed or are unknown, and a [`Histogram`](#04-histograms) of how long they took. `schema` describes them as JSON Schema.

| [INDEX] | [FEATURE]    | [ADDS]                                                                  |
| :-----: | :----------- | :---------------------------------------------------------------------- |
|  [01]   | `export`     | `OtlpExporter`, and with `storage` also `subscribe` and `deliver`       |
|  [02]   | `receive`    | `OtlpReceiver`, which hands each batch to a `Sink`                      |
|  [03]   | `prometheus` | `prometheus::Scraper`, which reads Prometheus and OpenMetrics endpoints |
|  [04]   | `storage`    | `TelemetryStore` with its queries                                       |
|  [05]   | `serve`      | `TelemetryServer`. Includes `export`, `receive` and `storage`           |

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

`Batch::new` takes those attributes with the records of one resource: log records, spans or metrics. For a batch of more than one resource, collect what `Record::of_resource` makes of each.

`Instrument::integer` and `Instrument::double` return a `Measurement`, or nothing for a value that is `None`, infinite or not a number. `with_attributes` adds attributes to each measurement of a list, and `metrics` turns those taken at one time into OTLP metrics. The start you give it applies to counters and deltas. Set `Measurement::start` where a count began at another time. `states` counts how many of a group are in each state, also those without any.

Programs without an exporter can still be read. `output_record` makes a log record of a line they print. When the line is a JSON object, the record takes its message, severity, trace, span and exception from it, under the names that pino, structlog, `tracing`, Serilog and the .NET console formatter use. Any other line is its own body, with the severity it begins with.

`record_journal` stores a line that states no severity as an error when it comes from `stderr`, and as information when it comes from `stdout`. The lines of a stack trace that Python, Node, .NET or Rust prints become one record when they come in one call. It names the exception, its message and the frame in the app's own code. `follow_journal` stores the entries of a stream and waits up to 100 ms for lines that belong together.

## [03]-[QUERIES]

Each `Query` selects an origin, a route and a period, and its filter picks the report. `TelemetryStore::read` returns a `Page` of the records.

| [INDEX] | [FILTER]        | [RECORDS]                                                          |
| :-----: | :-------------- | :----------------------------------------------------------------- |
|  [01]   | `BatchFilter`   | Metrics, logs and spans as they were sent                          |
|  [02]   | `ErrorFilter`   | Exceptions and failed spans, grouped by service, process and place |
|  [03]   | `TraceFilter`   | Traces with their spans in call order                              |
|  [04]   | `ServiceFilter` | Request durations from spans                                       |
|  [05]   | `RouteFilter`   | Request durations from the histograms of proxies and apps          |
|  [06]   | `ReleaseFilter` | Requests, latencies and restarts of releases by period             |
|  [07]   | `CopyFilter`    | Latest value and rate of a metric for each container of a process  |
|  [08]   | `SeriesFilter`  | Metrics over time                                                  |
|  [09]   | `QueueFilter`   | Batches that wait for their export, by destination and signal      |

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

- Queries cover the hour before `now` unless you state `since` and `until`
- Those that name a trace or a position cover all time, as does `QueueFilter`
- Each returns every match unless you set `limit`. `Page::omitted` then counts the rest
- For batches, `Page::omitted` is the sequence to continue from with `BatchFilter::before`
- `Batch::with_records` keeps the points, log records or spans at the positions you name, in the order the batch lists them
- Programs that learn the kind of a report at run time make a `Query<AnyFilter>` of its fields with `QueryKind::query`
- `Query<AnyFilter>` is read, followed and fetched like any other, and its page holds `AnyRecord`
- `follow` yields the current page, then a page each time records arrive that match. After a failure, it goes on from the last one
- Pages of routes, releases, copies and queues after a position have those something arrived for since, each over the period of the query
- What this store or a clone of it writes is reported at once, and what other processes write within a second
- `Page::after` is the position of a page. Give it to `Query::after` to read or follow what arrived later, whatever time the records state
- `trace` takes a trace ID, or a UUID such as the one of a release

Spans of a `Trace` stand depth first, each with its depth, service, timing, failure and attributes. The exceptions and log records of a span stand in its `events` by time. `Trace::events` has those whose span the store does not hold. The filter selects traces, so a trace also shows its spans in other services.

Set `origin.deployment` and the filter's `baseline` to compare 2 releases or edits. Requests report both timings, and print the change. Errors report how often the baseline had the same exception, and 0 marks a new one. Exceptions of different checkouts stay apart.

When spans share a start time, trace and span ID within a namespace, environment and checkout, reports use the copy received last. Series and ingress timings use the same rule for repeated measurements at one timestamp. Batch sequence breaks ties and determines the order of raw pages, even when an older batch arrives from another store. Spans and log records can state their own route and server address. Missing values come from the resource.

`BatchFilter::event` and `attributes` find log records by their event name and by attributes that all have to match. Both are in the index, up to 128 bytes for a name with its value, so a rare event costs the batches that hold it.

### [03.1]-[REQUESTS]

`RouteFilter` reads the histograms `http.server.request.duration` and `http.client.request.duration`, with explicit or exponential buckets.

- Without a deployment, a route has the requests its visitors sent, from the server histogram of the proxy
- With one, it has those the proxy passed on to that release, from the client histogram
- Where the app counts the same route under the service name of the proxy, each request counts once, from the histogram of the proxy
- Timings of a release and its `baseline` come from one source, as those of [releases](#032-releases) do
- Client histograms without `http.route` are calls of an app to another service and count for no route
- HTTP 5xx and the gRPC codes of a server fault are failures
- Calls whose gRPC status the proxy did not see count as `unknown`, unless the app counted them too
- WebSocket and SSE sessions count as requests and stay out of percentiles

When a series predates the query, its first reading establishes the starting counts. One that appears beside others of its resource starts at zero. A start time between readings or a decrease in any bucket marks a reset. Correcting a start time before both readings preserves the measured increase.

`Latency` has the percentiles in seconds. Each is an [`Estimate`](#04-histograms) with the bounds of its bucket, and spans give the exact value in all of them. `outcomes` counts the requests that succeeded, failed or are unknown, and `Outcomes::error_rate` leaves the unknown ones out.

### [03.2]-[RELEASES]

`ReleaseFilter` reads the release in `origin.deployment` and the one in `baseline` side by side, for a decision about a rollout. Without a deployment, it reads all releases together, for an objective over what visitors got.

It takes the requests of the first source that has any, and `source` names it:
1. Histograms of a proxy whose `route.target` is `ReleaseFilter::target`
2. Server histograms of the app
3. Server spans of the app

For a release, the proxy counts what it passed on. For all together, it counts what visitors sent, with the requests it refused itself.

`periods` has a `RequestPeriod` for each `step`, a minute by default, by the time it starts. Its `traffic` counts the requests that succeeded and failed, and has the latencies of those that did not fail in the buckets their source reported. Adding histograms keeps the bounds that all of them have.

- No periods: nobody read the release. `latest` is the time of its last reading, and `latest_batch` the batch it came in
- Periods with counts of 0: somebody read it, and no request came
- `outcomes` has `unknown` calls where the proxy missed the status of gRPC calls and neither histograms nor spans of the app have it
- `counted_after` is the last step before those whose requests a period holds. It lies further back when readings were missed
- Readings of the app stand in for the proxy where they cover all steps its periods hold and share none with a period it judged
- Requests between the last reading before `since` and the first after it are in no period. Begin 1 step earlier, and leave the first period out
- What a copy of an app counted after its last reading is in no period, as nobody can read it once the copy is gone. The proxy has these requests
- `restarts` has the growth of `container.restarts` over all copies, by the start of each step. It is empty where nobody read the counter

Parts of a release can lie in different stores, such as its requests on one machine and its copies on others. Ask each with the same `since` and `step`, and `ReleaseStatistics::joined` adds up what they answer. Where one store holds the histogram of the proxy and another that of the app, the requests count once.

### [03.3]-[COPIES]

`CopyFilter` lists every container of the origin that sent anything in the period. `reading` has the latest value, the rate since the reading before and the age, added over the series of the container. When metrics of one name state more than one `container.id`, the container read last counts alone. It is absent where the metric is. With `share_of`, value and rate are shares of the latest value of another metric, such as `container.cpu.time` of `container.cpu.limit`.

## [04]-[HISTOGRAMS]

`Histogram` holds explicit buckets, exponential histograms of OTLP and native histograms of Prometheus alike. `Point::distribution` reads it from a metric. Durations collect into one, as do pairs of an upper bound and its count, with `Duration::MAX` for the last bucket.

```rust
use zirbana_telemetry::metrics::points;
use zirbana_telemetry::{Batch, Histogram};

pub fn slow_share(earlier: &Batch, later: &Batch, limit: f64) -> Option<(f64, f64)> {
    let read = |batch: &Batch| batch.metrics().flat_map(|(_, metric)| points(metric)).filter_map(|point| point.distribution()?.value).sum::<Histogram>();
    let served = read(later).growth(&read(earlier)).share(limit)?;
    Some((1.0 - served.high?, 1.0 - served.low?))
}
```

- `+` adds histograms and keeps the bounds at which both counts are certain. Exponential ones meet at the coarser scale
- `growth` is what came between readings. Fewer values than before are a new count
- `quantile` and `share` return an `Estimate` with the bounds that are certain. One is absent where the bucket is open
- `exact` counts the values up to a bound where the buckets tell, and `within` gives the least and the most there can be
- Inside a bucket the estimate is linear for explicit bounds and logarithmic for exponential ones

## [05]-[STORE]

`record` returns after the batch and its deliveries are on disk. `record_journal` stores the entries a program reads from a journal and their last position in one transaction. After a restart the program resumes from `position`. `follow_journal` does this for a stream of entries, until the stream ends or fails. When it reads the entry at that position again, everything up to it is skipped. Positions are opaque and alone tell a repeat, so give each entry its own and keep one ordered reader per journal. When entries exceed the size limit together, they are stored in parts. One that exceeds it alone leaves an error in its place, with its program, time and trace, that names the limit.

- By default each batch expires 7 days after the `received` time you pass, even when a receiver is offline
- Recording the same batch and ID again extends retention. Records without a timestamp keep the first receipt time
- `apply_retention` sets age, size and export backlog of a signal for every program that uses the file, and `retention` returns them
- Expiration removes the oldest batches first
- Batches larger than the size limit fail with `StoreError::Oversized`
- `StoreError::kind` and `DeliveryError::kind` say in the words of `std::io::ErrorKind` what a failure asks of you
- `Retention::backlog` defaults to 256 MiB per signal and destination. Full queues drop the oldest deliveries and keep the batches until expiry
- Both size limits count compressed payload bytes. Destinations share a batch on disk. Allow additional space for indexes and the SQLite journal
- Writes, deliveries and `expire` enforce retention. A running receiver also expires batches between writes
- Each batch is stored once, however often it is recorded. Under one `identity`, content recorded later replaces what was there
- Without an `identity`, a batch takes one from its content and its latest time
- Records that state no time take that of their arrival, so batches of them stay apart
- Processes on one computer can share the file. A write that waits for more than 5 seconds fails
- Use one package version across processes sharing the file
- Schema changes copy rows by column name. Unmapped populated columns or constraint conflicts leave the original file intact
- After such a change, the next read or write builds the index again, batch by batch, also in a store that was open before
- Interrupted work goes on with the read or write after it

## [06]-[EXPORT]

`with_destinations` returns a handle to the same store, and each batch recorded through it is owed to the destinations you name there. You choose these names. `deliver` sends one destination what it has not received yet. Nothing is sent between your calls, so call it on a schedule or after each `record`. A `TelemetryServer` calls it for you.

`deliver` claims one pending batch at a time per signal and sends up to 128 per signal in parallel with the other signals. Another sender can resume an interrupted delivery once its timeout and a five-second grace period pass. Inspect `pending`, `failures` and `refused` even when the call succeeds. Receipts count whenever they arrive, also after another sender has taken over the batch. Nobody sends it again then, and when that sender gets an answer too, its answer stands. `failures` has the error that ended the delivery of a signal.

| [INDEX] | [ANSWER]                                                               | [BATCH]                                 |
| :-----: | :--------------------------------------------------------------------- | :-------------------------------------- |
|  [01]   | Accepted in part                                                       | `refused` counts the lost records       |
|  [02]   | HTTP 408, 429, 502, 503, 504                                           | Waits until the receiver allows a retry |
|  [03]   | Other HTTP errors, including 401 and 500                               | In `refused`, never sent again          |
|  [04]   | Permanent gRPC errors and `RESOURCE_EXHAUSTED` without a time to retry | In `refused`, never sent again          |
|  [05]   | Request or answer over its limit, 64 MiB and 4 MiB by default          | In `refused`, never sent again          |
|  [06]   | No answer within 10 seconds by default, or a network outage            | In `failures`, waits for the next call  |
|  [07]   | None, as the stored batch cannot be unpacked                           | In `refused`, never sent again          |

- Only this one call names a refused batch, so log it. The store owes it to that destination no longer
- `Destinations::identify_batches` is for a store with the same history, which then gets the ID and age of each batch. `of_store` sets it
- `Acceptance::store` is the ID of the store behind a `TelemetryServer`, which `TelemetryStore::identity` returns there
- Call `abandon` for a retired destination. Its queue goes, and a batch recorded for that name afterwards is owed again

`QueueFilter` reports each queue: pending batches and bytes, history among them, the oldest pending receipt, the last attempt, next availability, failure and cumulative dropped and refused batch counts. The origin and period of the query choose the pending batches that count.

`OtlpExporter::new` uses endpoints and headers from `Destinations` first, then the `OTEL_EXPORTER_OTLP` environment variables. Variables also set compression, certificates and timeout. `Destinations::variables` returns the endpoints, protocols and headers as such variables for another program, with the header values in plain text. `Destinations::beside` leaves out the signals for which that program already names an endpoint. `DeliveryError::disposition` says whether to drop the batch, send it again or wait for a change.

### [06.1]-[STORES_WITH_THE_SAME_HISTORY]

`subscribe` declares who receives the batches of a store, in order, and returns the `Forwarding` for a `TelemetryServer`.

```rust
use std::error::Error;

use jiff::Timestamp;
use reqwest::Url;
use zirbana_telemetry::TelemetryStore;
use zirbana_telemetry::export::Destinations;
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::serve::TelemetryServer;

pub async fn replicate(store: TelemetryStore, stores: Vec<(String, Url)>, shutdown: impl Future<Output = ()> + Send) -> Result<(), Box<dyn Error>> {
    let destinations = stores.into_iter().map(|(name, endpoint)| (name, Destinations::of_store(endpoint)));
    let forwarding = store.subscribe(destinations, std::env::vars_os(), Timestamp::now()).await?;
    TelemetryServer::new(store, Limits::default(), forwarding).forward(shutdown).await;
    Ok(())
}
```

Every destination receives the batches recorded for it. One with `identify_batches` also gets what the store held at first contact.

- New batches go first, then the history from the newest batch backwards
- Another store ID behind the endpoint is another history, as after the loss of a machine. It gets everything again
- What exceeds the backlog limit becomes history for a store, and is dropped for any other destination
- What waits for a destination that left goes as new batches to the first declared store
- Without a declared store, what waits for a store that left goes to each destination that is declared, and what waits for any other one is lost
- Call `subscribe` on a new first store before the collectors that send to it
- While nothing is declared, the stores that left stand in `Forwarding::former`
- Stores in `Forwarding::former` get what waits for them until they have all or it expires, and no new batch
- `QueueStatus::history` counts the batches still to be copied. A store has everything when `pending` is 0

Stores with the same history can pass it on to one collector outside, which gets each batch once. Their order in the declaration counts. The first store takes a batch together with the debt to the destinations behind it. The others get a copy afterwards, which they store and pass on to nobody. While the first one does not answer, the next one takes new batches with their debt, and the first gets copies of these once it is back.

- Batches this store itself owes to a destination without a store, such as the collector outside, go to all stores as copies
- What a store took and had not passed on when it was lost waits there until it is back. The other stores hold it, and do not pass it on
- Batches can go to the collector twice when the first store took them and its answer was lost
- When no store answered for a time, those that come back together can each take what waited, so the collector gets it from each

Receivers compare source receipt times, so an older copy cannot replace a newer batch with the same identity. New batches age from their last receipt there. History keeps its original receipt time and skips onward delivery.

One store at a time owes a batch to the collector outside:
- Whoever passes a batch on under an ID leaves its debt to the store that took it
- After that, the sender no longer owes it, also when it becomes a store itself or records the batch again
- Its own delivery to the collector then ends without a request
- Debts come back with a batch that arrives as new, after the store that had it lost its way to the collector
- Batches that a last destination accepted are never owed twice while the store holds them
- Let a store take batches only after it has called `subscribe`, as one that does not know the collector owes it nothing

### [06.2]-[EXPORT_WITHOUT_A_STORE]

`OtlpExporter::send` keeps no copy. It repeats a request within the timeout where the receiver allows it, then leaves the batch with you.

```rust
use std::error::Error;

use zirbana_telemetry::export::Disposition;
use zirbana_telemetry::{Batch, OtlpExporter};

pub async fn send(exporter: &OtlpExporter, batch: &Batch) -> Result<(), Box<dyn Error>> {
    match exporter.send(batch).await {
        Ok(acceptance) if acceptance.rejected > 0 => eprintln!("lost {} records: {}", acceptance.rejected, acceptance.message.unwrap_or_default()),
        Ok(_) => {}
        Err(error) if error.disposition() == Disposition::Refused => eprintln!("lost {} records: {error}", batch.record_count()),
        Err(error) => return Err(error.into()),
    }
    Ok(())
}
```

`Payload` holds a batch as an OTLP message in protobuf, with the ID and time it was recorded under. Pass on the one a `Sink` gets to relay a batch without decoding it, with fields this version does not know.

## [07]-[RECEIVER]

`OtlpReceiver` accepts OTLP over HTTP and gRPC on one port and hands each batch to your `Sink`. It needs the feature `receive` alone, and no store.

```rust
use std::error::Error;

use tokio::net::TcpListener;
use tokio::sync::mpsc;
use zirbana_telemetry::receive::{Limits, OtlpReceiver, Refusal, Sink, serve};
use zirbana_telemetry::{Acceptance, Batch, Payload, Protocol};

struct Queue(mpsc::Sender<Batch>);

impl Sink for Queue {
    async fn accept(&self, batch: Batch, _: Payload) -> Result<Acceptance, Refusal> {
        self.0.send(batch).await.map(|()| Acceptance::default()).map_err(|closed| Refusal::Storage(closed.into()))
    }
}

pub async fn receive(batches: mpsc::Sender<Batch>, shutdown: impl Future<Output = ()> + Send) -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind(("127.0.0.1", Protocol::HttpProtobuf.port().get())).await?;
    let receiver = OtlpReceiver::new(Queue(batches), Limits::default());
    serve(listener, receiver.clone().router(), Limits::default(), shutdown).await?;
    receiver.finish().await;
    Ok(())
}
```

- Senders get their answer once `accept` returns
- `Refusal::Size` and `Refusal::Content` end their retries, and `Refusal::Storage` asks for the batch again
- `Acceptance` tells the sender how many records your sink left out, a warning for it, and the ID of the store that has the batch
- `Payload` is the readable part of the message, with fields this version does not know
- `Payload::provenance` is what an `OtlpExporter` with `identify_batches` states
- Provenance holds the ID, the time of the recording and, for a copy, the time of its first receipt
- Records that cannot be read are left out, and the answer tells the sender how many and why
- Batches that arrived whole reach the sink even when their sender has left. `finish` waits for the last one
- `metrics` counts accepted records and refusals by reason, as Prometheus text
- `router` fits any `axum` server, for TLS and a login

### [07.1]-[SERVER]

`TelemetryServer` stores what other programs send and passes it on to the destinations you name. It needs the feature `serve`.

```toml
[dependencies]
tokio = { version = "1", features = ["net"] }
zirbana-telemetry = { git = "https://github.com/bsamiee/zirbana", rev = "<revision>", features = ["serve"] }
```

```rust
use std::error::Error;
use std::path::Path;

use tokio::net::TcpListener;
use zirbana_telemetry::export::{Destination, Destinations};
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::serve::TelemetryServer;
use zirbana_telemetry::storage::Forwarding;
use zirbana_telemetry::{OtlpExporter, TelemetryStore};

pub async fn collect(shutdown: impl Future<Output = ()> + Send + 'static) -> Result<(), Box<dyn Error>> {
    let store = TelemetryStore::new(Path::new("observations.sqlite3"));
    let listener = TcpListener::bind(("127.0.0.1", TelemetryServer::PORT.get())).await?;
    let destination = Destination { endpoint: "https://otlp.example.com".parse()?, protocol: None };
    let exporter = OtlpExporter::new(&Destinations::from(destination), std::env::vars_os())?;
    let forwarding = Forwarding { destinations: [("collector".to_owned(), exporter)].into(), ..Forwarding::default() };
    TelemetryServer::new(store, Limits::default(), forwarding).serve(listener, shutdown).await?;
    Ok(())
}
```

One port accepts OTLP and answers queries at `/query/<kind>`. It has no login and no TLS, so whoever reaches the address can read and write the store. For another address than loopback, put `TelemetryServer::router` behind a login in your own `axum` server.

`serve::fetch` puts a query to servers with the same history, in the order of the URLs you give, and returns what `TelemetryStore::read` returns at the first one that answers. When none does, `StoreError::Unanswered` says why for each. A refused query ends there, as every server would refuse it. `Limits` bound the time and the size of the response. Over HTTP, the fields of the query are its parameters, and a report refuses a parameter it does not have. `route` is an HTTP path such as `/orders`, or a host and path such as `api.example.org/orders`.

Requests for `text/event-stream` follow the query. Each event holds a page and its position as the event ID, so an `EventSource` resumes where it stopped. The streams end when the server shuts down.

Bind the listener before you serve, and `local_addr` tells its address. `Destinations::from` a `Destination` with the URL that reaches it, then `variables`, gives the settings with which another program sends its signals there.

`TelemetryServer` shows a page at `/`. It follows failures, traces, logs, requests and the use of each copy, grouped by checkout, session and process. `/?trace=<id>` opens one trace as a timeline with its exceptions and logs.

### [07.2]-[FORWARDING]

Each new batch is stored as owed to every destination in `Forwarding::destinations`. One that came from another store under an ID is owed only to destinations that get no IDs, as its sender delivers to the others itself. Copied history is owed to none.

While `serve` runs, it calls `deliver` independently for each destination. It drains a healthy queue immediately and polls idle or failing destinations every `Forwarding::interval`, 5 seconds by default. Refused batches and failures go to `tracing`. `serve` rejects a destination that points to its own address by IP or `localhost`. Behind a different name for the same address, and between servers that name each other, a batch comes back once and is known by its content. Batches whose records state no time are the exception, as each pass gives them another one, and go round without end.

`serve` runs forwarding until open connections end. With `router`, await `TelemetryServer::forward(shutdown)` beside your server. Both stop claiming deliveries on shutdown and allow up to `Limits::timeout` for active deliveries and expiry to finish. Dropping either future interrupts that wait. Unsettled batches stay in the store until expiry or the next `serve` or `deliver` with the same name. A batch interrupted in transit can arrive twice, and a `TelemetryServer` stores it once.

Senders get a success once their batch is stored. They can lose records when the server refuses data or accepts only part of it.

- They drop a malformed batch, one over 64 MiB and one in another format. `Limits` changes the size
- One whose ID and age cannot be read is refused as well, since it would be stored a second time without them
- They send it again after HTTP 503, when it took over 10 seconds or the write failed, as on a full disk
- Batches they send again after a lost answer are stored once
- `/metrics` adds pending batches and bytes, dropped deliveries and export refusals per signal and destination
- After `shutdown`, `serve` stores each batch that arrived whole and returns

## [08]-[SCRAPING]

`Scraper::scrape` reads one endpoint without a retry, and a loopback address without the proxy of the environment. `parse` reads a response you fetched yourself. `announced` takes its `Format` from the content type, and with `TextFormat::Guess` the text decides.

| [INDEX] | [HISTOGRAM]                      | [EXPOSITION]                               | [IN_OTLP]             |
| :-----: | :------------------------------- | :----------------------------------------- | :-------------------- |
|  [01]   | Native, exponential buckets      | Protobuf                                   | Exponential histogram |
|  [02]   | Native, custom buckets           | Any, as Prometheus exposes them as classic | Explicit histogram    |
|  [03]   | Classic                          | Any                                        | Explicit histogram    |
|  [04]   | Classic and native in one series | Protobuf                                   | Exponential histogram |

- It asks for protobuf first, then OpenMetrics 1.0 and the text of Prometheus
- It does not ask for OpenMetrics 2.0, as the Python client announces that version and still writes 1.0
- When it cannot read a family of a protobuf answer, it asks once for text in the time left, as encoders can leave out a zero that text states
- When a native histogram contradicts itself, its classic buckets take its place
- Counts of a float histogram are read when they are whole numbers
- Series that OTLP cannot hold are left out and named in `Scrape::errors`, such as gauge histograms and fractional counts
- `Target::attributes` describe what you scrape. The labels `job` and `instance` and those of `target_info` add what they leave open
- Where the labels contradict them, the attributes win, and `job` and `instance` stay as `prometheus.job` and `prometheus.instance`
- With `honor_labels` the labels win, as with this setting in Prometheus, and each `job` and `instance` becomes a resource of its own

## [09]-[LIMITS_OF_QUERIES]

- Steps without a measurement have no sample, and the store cannot tell why one is missing
- Each series sample gives its original time and its age when queried
- `StoredSeries::subject` keeps the metric name, unit and instrument
- When a point and its resource share a label, the point label takes the prefix `point.`
- Labels that conflict with a metric field or a prefixed label take `resource.` or `point.` according to their source
- `ServiceFilter` counts the spans in the store. When an app samples its traces, it counts the sample
