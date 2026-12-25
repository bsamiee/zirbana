#![feature(array_try_map, nonpoison_mutex, sync_nonpoison)]

use core::error::Error;
use core::iter;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use axum::Router;
use axum::extract::Request;
use axum::http::header::{ACCEPT, CONTENT_TYPE};
use axum::http::{StatusCode, Uri};
use axum::middleware::{Next, from_fn};
use axum::response::IntoResponse;
use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{KeyValue, any_value};
use opentelemetry_proto::tonic::logs::v1::SeverityNumber;
use opentelemetry_proto::tonic::metrics::v1::metric::Data;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value as Number;
use opentelemetry_proto::tonic::metrics::v1::summary_data_point::ValueAtQuantile;
use opentelemetry_proto::tonic::metrics::v1::{
    AggregationTemporality, ExponentialHistogram, ExponentialHistogramDataPoint, Gauge, Histogram, HistogramDataPoint, Metric, NumberDataPoint, Summary, SummaryDataPoint,
    exponential_histogram_data_point,
};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_proto::tonic::trace::v1::{Span, Status};
use reqwest::{Client, Response, Url};
use serde_json::{Value, json};
use strum::VariantArray;
use tempfile::TempDir;
use tokio::task::spawn_blocking;
use tokio::time::{sleep, timeout};
use zirbana_docker_tests::{docker, named};
use zirbana_faults::wire::served;
use zirbana_telemetry::export::{Delivery, Destination, Destinations};
use zirbana_telemetry::prometheus::scrape;
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::signals::{log_record, resource_attributes, resource_logs, resource_metrics, resource_spans};
use zirbana_telemetry::storage::Query;
use zirbana_telemetry::{Batch, OtlpExporter, OtlpReceiver, Protocol, ServiceIdentity, TelemetryStore};

type Failure = Box<dyn Error + Send + Sync>;

// --- [VALUES] --------------------------------------------------------------------------

const COLLECTOR: &str = "ghcr.io/open-telemetry/opentelemetry-collector-releases/opentelemetry-collector-contrib:0.167.0@sha256:f563e1c93442c64c14b6922c9ec92ef611b74af509987e17014e685d64f2b8d0";
const PROMETHEUS: &str = "quay.io/prometheus/prometheus:v3.17.0@sha256:6f3b8b7ead4fb2d146b89503b5d244ee51dfa58316badee0fabbbca78c141438";
const SOURCES: [(&str, &[&str], &str); 4] = [
    ("node", &["quay.io/prometheus/node-exporter:v1.13.1@sha256:011e2d12c5bff759b90804bda642664775d7b4b127bf5148539bb82d3f590bb7"], "--web.listen-address="),
    ("prometheus", &[PROMETHEUS, "--config.file=/etc/prometheus/prometheus.yml", "--web.enable-lifecycle"], "--web.listen-address="),
    (
        "traefik",
        &["ghcr.io/traefik/traefik:v3.8.3@sha256:06107e29a84b949f5c194b49407c5d09370ebc7e43d4fb1ae2b4652231cf7fb7", "--metrics.prometheus=true", "--api.insecure=true"],
        "--entrypoints.traefik.address=",
    ),
    ("victoria", &["quay.io/victoriametrics/victoria-metrics:v1.159.0@sha256:96d3d5b7f49e031b9fab57f4972ac792486fa0efa562bcc3b3113dffb6e1ea14"], "-httpListenAddr="),
];
const FORMATS: [&str; 2] = ["application/vnd.google.protobuf;proto=io.prometheus.client.MetricFamily;encoding=delimited", "text/plain;version=0.0.4"];
const PATIENCE: Duration = Duration::from_secs(30);

// --- [SERVERS] -------------------------------------------------------------------------

async fn running(purpose: &'static str, options: Vec<String>) -> Result<String, Failure> {
    let started = spawn_blocking(move || {
        let name = named(purpose)?;
        let options = options.iter().map(String::as_str);
        docker(&["run", "--detach", "--name", &name, "--network=host", "--user=0"].into_iter().chain(options).collect::<Vec<_>>(), "")?;
        Ok::<_, std::io::Error>(name)
    });
    Ok(started.await??)
}

fn unused<const COUNT: usize>() -> std::io::Result<[SocketAddr; COUNT]> {
    let held = [(); COUNT].try_map(|()| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)))?;
    held.each_ref().try_map(TcpListener::local_addr)
}

async fn until<T>(attempt: impl AsyncFn() -> Result<Option<T>, Failure>) -> Result<T, Failure> {
    let tried = async {
        loop {
            match attempt().await {
                Ok(Some(done)) => break done,
                Ok(None) | Err(_) => sleep(Duration::from_millis(100)).await,
            }
        }
    };
    match timeout(PATIENCE, tried).await {
        Ok(done) => Ok(done),
        Err(_) => attempt().await?.ok_or_else(|| format!("nothing after {PATIENCE:?}").into()),
    }
}

async fn asked(client: &Client, address: &str, accept: &str) -> Result<Response, Failure> { Ok(client.get(address).header(ACCEPT, accept).send().await?.error_for_status()?) }

// --- [PROMETHEUS] ----------------------------------------------------------------------

fn series<Text: AsRef<str>>(metric: &str, labels: impl IntoIterator<Item = (Text, Text)>) -> String {
    let named = |(name, value): (Text, Text)| {
        let bound = matches!(name.as_ref(), "le" | "quantile").then(|| value.as_ref().parse::<f64>().ok()).flatten();
        format!("{}={}", name.as_ref(), bound.map_or_else(|| value.as_ref().to_owned(), |bound| bound.to_string()))
    };
    format!("{metric}{{{}}}", labels.into_iter().filter(|(name, _)| !matches!(name.as_ref(), "__name__" | "job" | "instance")).map(named).sorted().join(","))
}

fn distribution(count: &str, sum: &str, buckets: impl IntoIterator<Item = (f64, String)>) -> Result<String, Failure> {
    let buckets = buckets.into_iter().map(|(bound, held)| format!("{bound:.6e}:{held}")).join(" ");
    Ok(format!("{} {} {buckets}", count.parse::<f64>()?, sum.parse::<f64>()?))
}

fn read_by_prometheus(answer: &Value) -> Result<BTreeMap<String, String>, Failure> {
    let text = |held: &Value| held.as_str().unwrap_or_default().to_owned();
    let rows = answer.pointer("/data/result").and_then(Value::as_array).ok_or("no result")?;
    let read = |row: &Value| -> Result<(String, String), Failure> {
        let labels = row.get("metric").and_then(Value::as_object).ok_or("a series without labels")?;
        let named = series(&text(labels.get("__name__").unwrap_or_default()), labels.iter().map(|(name, value)| (name.clone(), text(value))));
        let value = match (row.pointer("/value/1"), row.pointer("/histogram/1")) {
            (Some(value), _) => text(value).parse::<f64>()?.to_string(),
            (_, Some(held)) => {
                let buckets = held.get("buckets").and_then(Value::as_array).into_iter().flatten();
                let buckets = buckets.filter_map(|bucket| Some((bucket.get(2)?.as_str()?.parse::<f64>().ok()?, text(bucket.get(3)?))));
                distribution(&text(held.get("count").unwrap_or_default()), &text(held.get("sum").unwrap_or_default()), buckets)?
            }
            _ => return Err(format!("{row} holds no value").into()),
        };
        Ok((named, value))
    };
    rows.iter().map(read).collect()
}

#[expect(clippy::cast_precision_loss, reason = "Prometheus reads whole numbers as doubles too")]
fn read_by_us(metric: &Metric) -> Result<Vec<(String, String)>, Failure> {
    let labels = |held: &[KeyValue]| {
        let text = |pair: &KeyValue| if let Some(any_value::Value::StringValue(text)) = pair.value.as_ref().and_then(|value| value.value.as_ref()) { text.clone() } else { String::new() };
        held.iter().map(|pair| (pair.key.clone(), text(pair))).collect::<Vec<_>>()
    };
    let with = |held: &[KeyValue], name: &str, bound: f64| labels(held).into_iter().chain([(name.to_owned(), bound.to_string())]).collect::<Vec<_>>();
    let name = &metric.name;
    let numbers = |points: &[NumberDataPoint]| {
        let value = |held: &NumberDataPoint| match held.value {
            Some(Number::AsInt(value)) => (value as f64).to_string(),
            Some(Number::AsDouble(value)) => value.to_string(),
            None => "absent".to_owned(),
        };
        points.iter().map(|held| (series(name, labels(&held.attributes)), value(held))).collect::<Vec<_>>()
    };
    let totals = |held: &[KeyValue], count: u64, sum: f64| [("count", count.to_string()), ("sum", sum.to_string())].map(|(part, value)| (series(&format!("{name}_{part}"), labels(held)), value));
    Ok(match metric.data.as_ref().ok_or("a metric without data")? {
        Data::Gauge(held) => numbers(&held.data_points),
        Data::Sum(held) => numbers(&held.data_points),
        Data::Summary(held) => {
            let read = held.data_points.iter().flat_map(|point| {
                let quantiles = point.quantile_values.iter().map(|share| (series(name, with(&point.attributes, "quantile", share.quantile)), share.value.to_string()));
                iter::chain(totals(&point.attributes, point.count, point.sum), quantiles).collect::<Vec<_>>()
            });
            read.collect()
        }
        Data::Histogram(held) => {
            let read = held.data_points.iter().flat_map(|point| {
                let bounds = point.explicit_bounds.iter().copied().chain([f64::INFINITY]);
                let counted = point.bucket_counts.iter().scan(0, |total, count| {
                    *total += count;
                    Some(*total)
                });
                let buckets = bounds.zip(counted).map(|(bound, count)| (series(&format!("{name}_bucket"), with(&point.attributes, "le", bound)), count.to_string()));
                iter::chain(totals(&point.attributes, point.count, point.sum.unwrap_or(f64::NAN)), buckets).collect::<Vec<_>>()
            });
            read.collect()
        }
        Data::ExponentialHistogram(held) => {
            let read = held.data_points.iter().map(|point| {
                let zeros = (point.zero_count > 0).then(|| (point.zero_threshold, point.zero_count.to_string()));
                let above = point.positive.iter().flat_map(|side| (side.offset + 1..).zip(&side.bucket_counts)).filter(|(_, count)| **count > 0);
                let above = above.map(|(index, count)| ((f64::from(index) * (-f64::from(point.scale)).exp2()).exp2(), count.to_string()));
                Ok((series(name, labels(&point.attributes)), distribution(&point.count.to_string(), &point.sum.unwrap_or(f64::NAN).to_string(), iter::chain(zeros, above))?))
            });
            read.collect::<Result<_, Failure>>()?
        }
    })
}

#[tokio::test]
async fn a_scrape_reads_every_series_that_prometheus_reads() -> Result<(), Failure> {
    let client = Client::new();
    let addresses = unused::<{ SOURCES.len() }>()?;
    let started = SOURCES.iter().zip(addresses).map(async |((name, options, listening), address)| {
        let options = options.iter().map(|&option| option.to_owned()).chain([format!("{listening}{address}")]).collect();
        Ok::<_, Failure>((*name, (running(name, options).await?, format!("http://{address}"))))
    });
    let started = join_all(started).await.into_iter().collect::<Result<BTreeMap<_, _>, _>>()?;
    let (judge, prometheus) = started.get("prometheus").cloned().ok_or("the judge")?;
    let expositions = started.iter().map(|(name, (_, address))| (*name, address)).cartesian_product(FORMATS).map(async |((name, address), format)| {
        let answer = until(async || asked(&client, &format!("{address}/metrics"), format).await.map(Some)).await?;
        let media = answer.headers().get(CONTENT_TYPE).ok_or("a content type")?.clone();
        Ok::<_, Failure>(((name, media.to_str()?.split(';').next().unwrap_or_default().replace(['/', '.'], "-")), (media, answer.bytes().await?)))
    });
    let expositions = join_all(expositions).await.into_iter().map(|read| read.map(|((name, media), held)| (format!("{name}-{media}"), held))).collect::<Result<BTreeMap<_, _>, _>>()?;
    let jobs = expositions.keys().cloned().collect::<Vec<_>>();
    assert_eq!(jobs.len(), 7, "three servers know protobuf and text, and one text alone: {jobs:?}");

    let answer = async move |uri: Uri| expositions.get(uri.path().trim_start_matches('/')).map(|(media, body)| ([(CONTENT_TYPE, media.clone())], body.clone())).ok_or(StatusCode::NOT_FOUND);
    let (endpoint, _serving) = served(Router::new().fallback(answer)).await?;
    let target = endpoint.trim_start_matches("http://");
    let watched =
        jobs.iter().map(|job| json!({ "job_name": job, "metrics_path": format!("/{job}"), "honor_labels": true, "scrape_native_histograms": true, "static_configs": [{ "targets": [target] }] }));
    let config = json!({ "global": { "scrape_interval": "1s", "scrape_timeout": "1s" }, "scrape_configs": watched.collect::<Vec<_>>() }).to_string();
    spawn_blocking(move || docker(&["exec", "--interactive", "--user=0", &judge, "sh", "-c", "cat > /etc/prometheus/prometheus.yml"], &config)).await??;
    client.post(format!("{prometheus}/-/reload")).send().await?.error_for_status()?;

    let query = async |stated: &str| Ok::<_, Failure>(client.get(Url::parse_with_params(&format!("{prometheus}/api/v1/query"), [("query", stated)])?).send().await?.json::<Value>().await?);
    until(async || {
        let up = query("up == 1").await?;
        Ok((up.pointer("/data/result").and_then(Value::as_array).is_some_and(|held| held.len() == jobs.len())).then_some(()))
    })
    .await?;
    for job in &jobs {
        let judged = read_by_prometheus(&query(&format!("{{job=\"{job}\",__name__!~\"up|scrape_(duration|samples|series)_.*\"}}")).await?)?;
        let read = scrape(&client, &format!("{endpoint}/{job}").parse()?, PATIENCE, NonZero::<u64>::MAX, Resource::default()).await?;
        let ours = read.batch.metrics().map(|(_, metric)| read_by_us(metric)).flatten_ok().collect::<Result<Vec<_>, _>>()?;
        let twice = ours.iter().map(|(named, _)| named).duplicates().take(4).collect::<Vec<_>>();
        assert!(twice.is_empty() && read.refused.is_empty(), "{job}: read twice {twice:?}, refused {:?}", read.refused);
        let ours = ours.into_iter().collect::<BTreeMap<_, _>>();
        let apart = |one: &BTreeMap<String, String>, other: &BTreeMap<String, String>| {
            one.iter().filter(|(named, value)| other.get(*named) != Some(value)).map(|(named, value)| format!("{named} {value}")).take(6).collect::<Vec<_>>()
        };
        assert!(judged.len() > 30, "{job} holds {} series", judged.len());
        assert_eq!((apart(&ours, &judged), apart(&judged, &ours)), (Vec::new(), Vec::new()), "{job}: ours, then those of Prometheus");
    }
    Ok(())
}

// --- [COLLECTOR] -----------------------------------------------------------------------

async fn collector(exporters: Value, environment: &str) -> Result<(String, [String; 2]), Failure> {
    let [grpc, http] = unused()?;
    let named = exporters.as_object().ok_or("exporters")?.keys().cloned().collect::<Vec<_>>();
    let pipeline = json!({ "receivers": ["otlp"], "processors": ["resourcedetection"], "exporters": named });
    let pipelines = ["metrics", "logs", "traces"].map(|signal| (signal.to_owned(), pipeline.clone())).into_iter().collect::<serde_json::Map<_, _>>();
    let config = json!({
        "receivers": { "otlp": { "protocols": { "grpc": { "endpoint": grpc }, "http": { "endpoint": http } } } },
        "processors": { "resourcedetection": { "detectors": ["env"] } },
        "exporters": exporters,
        "service": {
            "telemetry": { "metrics": { "level": "none" } },
            "pipelines": pipelines,
        },
    });
    let options = [format!("--env=CONFIG={config}"), format!("--env=OTEL_RESOURCE_ATTRIBUTES={environment}"), COLLECTOR.to_owned(), "--config=env:CONFIG".to_owned()];
    let name = running("collector", options.to_vec()).await?;
    let addresses = [grpc, http].map(|address| format!("http://{address}"));
    until(async || Ok(Some(Client::new().get(format!("http://{http}")).send().await?))).await?;
    Ok((name, addresses))
}

fn sent(identity: &ServiceIdentity) -> [Batch; 3] {
    let (at, start) = (1_795_592_607_000_000_000, 1_795_592_600_000_000_000);
    let double = |value| NumberDataPoint { time_unix_nano: at, value: Some(Number::AsDouble(value)), ..NumberDataPoint::default() };
    let numbers = [1.5, f64::NAN, f64::INFINITY, f64::NEG_INFINITY].map(double).into_iter().chain([NumberDataPoint { value: Some(Number::AsInt(9_007_199_254_740_993)), ..double(0.0) }]).collect();
    let classic =
        HistogramDataPoint { start_time_unix_nano: start, time_unix_nano: at, count: 7, sum: Some(17.5), bucket_counts: vec![2, 5], explicit_bounds: vec![0.25], ..HistogramDataPoint::default() };
    let positive = Some(exponential_histogram_data_point::Buckets { offset: -3, bucket_counts: vec![1, 0, 2] });
    let native = ExponentialHistogramDataPoint {
        start_time_unix_nano: start,
        time_unix_nano: at,
        count: 4,
        sum: Some(2.5),
        scale: 2,
        zero_count: 1,
        positive,
        negative: Some(<_>::default()),
        zero_threshold: 1.0e-6,
        ..<_>::default()
    };
    let quantile_values = vec![ValueAtQuantile { quantile: 0.5, value: f64::NAN }, ValueAtQuantile { quantile: 0.9, value: 3.0 }];
    let summary = SummaryDataPoint { start_time_unix_nano: start, time_unix_nano: at, count: 3, sum: 9.0, quantile_values, ..SummaryDataPoint::default() };
    let aggregation_temporality = AggregationTemporality::Cumulative.into();
    let data = [
        ("load", Data::Gauge(Gauge { data_points: numbers })),
        ("wait", Data::Histogram(Histogram { data_points: vec![classic], aggregation_temporality })),
        ("size", Data::ExponentialHistogram(ExponentialHistogram { data_points: vec![native], aggregation_temporality })),
        ("pause", Data::Summary(Summary { data_points: vec![summary] })),
    ];
    let metrics = data.map(|(name, data)| Metric { name: name.to_owned(), unit: "s".to_owned(), data: Some(data), ..Metric::default() }).to_vec();
    let log =
        log_record(Timestamp::from_second(1_795_592_607).unwrap_or_default(), SeverityNumber::Error, "card.declined", "declined ünïcode\n\"twice\"".to_owned(), [opentelemetry::KeyValue::new(
            "attempt", 2,
        )]);
    let span = Span {
        trace_id: vec![7; 16],
        span_id: vec![9; 8],
        name: "GET /cart".to_owned(),
        kind: 2,
        start_time_unix_nano: start,
        end_time_unix_nano: at,
        status: Some(Status::default()),
        ..Span::default()
    };
    [
        Batch::Metrics(ExportMetricsServiceRequest { resource_metrics: vec![resource_metrics(identity.attributes(), metrics)] }),
        Batch::Logs(ExportLogsServiceRequest { resource_logs: vec![resource_logs(identity.attributes(), vec![log])] }),
        Batch::Traces(ExportTraceServiceRequest { resource_spans: vec![resource_spans(identity.attributes(), vec![span])] }),
    ]
}

fn plain(document: Value) -> Value {
    match document {
        Value::Object(members) => members
            .into_iter()
            .map(|(name, member)| (name, plain(member)))
            .filter(|(_, member)| !matches!(member, Value::Null) && *member != "0" && *member != "" && *member != json!([]) && *member != json!({}) && *member != false)
            .collect(),
        Value::Array(items) if items.iter().all(|item| item.get("key").is_some()) => items.into_iter().map(plain).sorted_by_key(ToString::to_string).collect(),
        Value::Array(items) => items.into_iter().map(plain).collect(),
        Value::Number(number) => number.as_f64().map(|number| number.to_string()).into(),
        other => other,
    }
}

async fn deliver(addresses: &[String; 2], protocol: Protocol, compression: &str, batches: &[Batch]) -> Result<(), Failure> {
    let [grpc, http] = addresses;
    let endpoint = if protocol == Protocol::Grpc { grpc } else { http }.parse()?;
    let destinations = Destinations::from(Destination { endpoint, protocol: Some(protocol) });
    let exporter = OtlpExporter::new(&destinations, [("OTEL_EXPORTER_OTLP_COMPRESSION".into(), compression.into())])?;
    for batch in batches {
        assert_eq!(exporter.send(batch).await?, Delivery::Accepted { warning: None }, "{protocol} {compression} {}", batch.signal());
    }
    Ok(())
}

#[tokio::test]
async fn a_collector_holds_what_was_sent_over_every_protocol() -> Result<(), Failure> {
    let described = ServiceIdentity { version: Some("r7".to_owned()), ..ServiceIdentity::new("shop", "review, blue=25%", "orders") };
    let (name, addresses) = collector(json!({ "file": { "path": "/dev/stdout" } }), &resource_attributes(described.attributes())).await?;
    let ways = Protocol::VARIANTS.iter().cartesian_product(["none", "gzip"]).collect::<Vec<_>>();
    let mut expected = Vec::new();
    for (protocol, compression) in ways {
        let instance = Some(format!("{protocol} {compression}"));
        deliver(&addresses, *protocol, compression, &sent(&ServiceIdentity { instance: instance.clone(), ..ServiceIdentity::default() })).await?;
        expected.extend(
            sent(&ServiceIdentity { instance, ..described.clone() })
                .iter()
                .map(|batch| Ok(plain(String::from_utf8(batch.encode(Protocol::HttpJson)?)?.parse()?).to_string()))
                .collect::<Result<Vec<_>, Failure>>()?,
        );
    }
    let count = expected.len();
    let held = until(async || {
        let container = name.clone();
        let log = spawn_blocking(move || docker(&["logs", &container], "")).await??;
        let held = log.lines().map(|line| Ok(plain(line.parse()?).to_string())).collect::<Result<BTreeSet<_>, serde_json::Error>>()?;
        Ok((held.len() == count).then_some(held))
    });
    assert_eq!(held.await?, expected.into_iter().collect());
    Ok(())
}

#[tokio::test]
async fn what_a_collector_forwards_is_stored_though_the_first_answer_was_503() -> Result<(), Failure> {
    let folder = TempDir::new()?;
    let store = TelemetryStore::new(&folder.path().join("history.sqlite"));
    let refused = Arc::<Mutex<BTreeSet<(String, String)>>>::default();
    let seen = Arc::clone(&refused);
    let once = from_fn(move |request: Request, next: Next| {
        let way = (request.uri().path().to_owned(), format!("{:?}", request.headers().get(CONTENT_TYPE)));
        let is_first = seen.lock().insert(way);
        async move { if is_first { StatusCode::SERVICE_UNAVAILABLE.into_response() } else { next.run(request).await } }
    });
    let (endpoint, _serving) = served(OtlpReceiver::new(store.clone(), Limits::default()).router().layer(once)).await?;
    let retry = json!({ "initial_interval": "100ms" });
    let exporters = json!({
        "otlp": { "endpoint": endpoint.trim_start_matches("http://").parse::<SocketAddr>()?.to_string(), "tls": { "insecure": true }, "retry_on_failure": retry },
        "otlphttp/proto": { "endpoint": endpoint, "encoding": "proto", "retry_on_failure": retry },
        "otlphttp/json": { "endpoint": endpoint, "encoding": "json", "retry_on_failure": retry },
    });
    let (_name, addresses) = collector(exporters, "").await?;
    let batches = sent(&ServiceIdentity::new("shop", "production", "orders"));
    deliver(&addresses, Protocol::HttpProtobuf, "none", &batches).await?;
    let held = until(async || {
        let page = store.batches(&Query { since: Some(Timestamp::UNIX_EPOCH), ..Query::default() }, Timestamp::now()).await?;
        Ok((page.records.len() == 9).then(|| page.records.into_iter().map(|stored| format!("{:?}", stored.batch)).sorted().collect::<Vec<_>>()))
    });
    assert_eq!(held.await?, batches.iter().flat_map(|batch| iter::repeat_n(format!("{batch:?}"), 3)).sorted().collect::<Vec<_>>());
    assert_eq!(refused.lock().len(), 9, "each signal was refused once over each protocol");
    Ok(())
}
