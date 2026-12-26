use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::{StreamExt, future::OptionFuture, stream};
use jiff::{SignedDuration, Timestamp};
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, Histogram, HistogramDataPoint, Metric, metric::Data, number_data_point::Value};
use opentelemetry_proto::tonic::resource::v1::Resource;
use opentelemetry_semantic_conventions::attribute::{CONTAINER_ID, HTTP_ROUTE, SERVER_ADDRESS};
use serde::{Deserialize, Serialize};
use zirbana::environment::Environment;
use zirbana::route::Addressed;
use zirbana_docker::{Docker, Project};
use zirbana_monitoring::Probe;
use zirbana_monitoring::probes::{ProbeIdentity, Target};
use zirbana_reverse_proxy::traefik::{Proxy, configuration::Router};
use zirbana_telemetry::metrics::{Instrument, Point, Series, metrics, number, points};
use zirbana_telemetry::prometheus;
use zirbana_telemetry::signals::{text, unix_nanos};
use zirbana_telemetry::{Batch, ServiceIdentity};

use super::{Reading, Sampling};
use crate::ingress::{self, Entry, ProxyContainer, Publication, running_proxy};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Route {
    host: String,
    path: Option<String>,
    target: String,
    entry: Entry,
}

impl Route {
    pub(super) fn declared(environment: &Environment, routes: &[Addressed]) -> Vec<Self> {
        let certified = environment.public_ingress(routes).is_some_and(|public| public.certificates.is_some());
        routes
            .iter()
            .filter_map(|stated @ Addressed { address, route }| {
                let target = route.target.declared()?.to_string();
                let path = route.path.as_ref().map(ToString::to_string);
                Some(Self { host: address.fqdn.to_string(), path, target, entry: ingress::entry(stated, certified) })
            })
            .collect()
    }

    fn router(&self, entry: Entry) -> String { Router::identifier(entry.into(), &self.host, self.path.as_deref()) }

    fn attributes(&self, entry: Entry) -> [KeyValue; 4] {
        [
            KeyValue::new(SERVER_ADDRESS, self.host.clone()),
            KeyValue::new(HTTP_ROUTE, self.path.clone().unwrap_or_else(|| "/".to_owned())),
            KeyValue::new("route.target", self.target.clone()),
            KeyValue::new("traefik.entry_point", <&str>::from(entry)),
        ]
    }
}

#[derive(Default)]
struct Traffic {
    started: Option<Timestamp>,
    routers: BTreeMap<String, BTreeMap<String, Vec<HistogramDataPoint>>>,
    failure: Option<String>,
}

impl Traffic {
    fn from_scrape(prometheus::Scrape { batch, refused }: prometheus::Scrape) -> Self {
        let failure = (!refused.is_empty()).then(|| refused.iter().map(|error| Report::new(error).to_string()).collect::<Vec<_>>().join("\n"));
        let process = batch.metrics().find(|(_, metric)| metric.name == "process_start_time_seconds");
        let started = process.and_then(|(_, metric)| {
            let seconds = points(metric).flat_map(Point::readings).find_map(|reading| reading.value)?;
            Timestamp::UNIX_EPOCH.checked_add(SignedDuration::try_from_secs_f64(seconds).ok()?).ok()
        });
        let failure = failure.or_else(|| started.is_none().then(|| "the proxy did not report when it started".to_owned()));
        let mut observations = Self { started, failure, ..Self::default() };
        let Batch::Metrics(response) = batch else { return observations };
        let all = response.resource_metrics.into_iter().flat_map(|held| held.scope_metrics).flat_map(|held| held.metrics);
        let requests = all.filter(|metric| metric.name == "traefik_router_request_duration_seconds").filter_map(|metric| match metric.data? {
            Data::Histogram(histogram) => Some(histogram.data_points),
            _ => None,
        });
        for mut point in requests.flatten() {
            let label = |name| text(&point.attributes, name)?.strip_suffix("@file").map(str::to_owned);
            if let Some((router, service)) = label("router").zip(label("service")) {
                point.attributes.retain(|attribute| !["router", "service"].contains(&attribute.key.as_str()));
                observations.routers.entry(router).or_default().entry(service).or_default().push(point);
            }
        }
        observations
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn observe(docker: &Docker, project: &Project, stated: &[Route], identity: &ServiceIdentity, sampling: &Sampling) -> Vec<Reading> {
    let local = stated.iter().filter(|route| route.entry == Entry::Tls).map(|route| route.host.clone()).collect::<BTreeSet<_>>();
    let external = stated.iter().filter(|route| route.entry == Entry::Edge).map(|route| route.host.as_str()).collect::<BTreeSet<_>>();
    let ingress = ServiceIdentity { name: Some("ingress".to_owned()), ..identity.clone() };
    let served = async {
        let proxy = sampling.within("locate the ingress proxy", running_proxy(docker, project)).await;
        match proxy {
            Ok(Some(proxy)) => reading(&proxy, stated, &local, &ingress, sampling).await,
            Ok(None) => {
                let observed = Timestamp::now();
                let failure = "the route has no running ingress proxy";
                let routes = stated.iter().flat_map(|route| {
                    [
                        Reading::new(ingress.clone(), "route", observed, route.attributes(route.entry), Ok(available(observed, false))),
                        Reading::new(ingress.clone(), "route-traffic", observed, route.attributes(route.entry), Err(failure.to_owned())),
                    ]
                });
                let certificates = local.iter().map(|host| certificate(&ingress, host, observed, Err(failure.to_owned())));
                routes.chain(certificates).collect()
            }
            Err(source) => {
                let observed = Timestamp::now();
                let error = Report::new(&source).to_string();
                let routes = stated.iter().flat_map(|route| ["route", "route-traffic"].map(|kind| Reading::new(ingress.clone(), kind, observed, route.attributes(route.entry), Err(error.clone()))));
                let certificates = local.iter().map(|host| certificate(&ingress, host, observed, Err(error.clone())));
                routes.chain(certificates).collect()
            }
        }
    };
    let outside = stream::iter(external).map(|host| edge_certificate(&ingress, host, sampling)).buffer_unordered(sampling.parallel.get()).collect::<Vec<_>>();
    let (mut observed, edge) = tokio::join!(Box::pin(served), outside);
    observed.extend(edge);
    observed
}

async fn reading(proxy: &Proxy<ProxyContainer<'_>>, stated: &[Route], names: &BTreeSet<String>, identity: &ServiceIdentity, sampling: &Sampling) -> Vec<Reading> {
    let reads = OptionFuture::from((!names.is_empty()).then(|| sampling.within("read ingress certificates", proxy.certificate_expirations(names))));
    let (loaded, exposition, certificates) = tokio::join!(sampling.within("read live ingress routes", proxy.loaded()), sampling.within("scrape ingress metrics", proxy.metrics()), reads,);
    let at = Timestamp::now();
    let loaded = loaded.map_err(|error| Report::new(&error).to_string());
    let status = stated.iter().map(|route| {
        let active = loaded.as_ref().map(|held| held.routed_service(&route.router(route.entry))).map_err(Clone::clone);
        let deployment = active.as_ref().ok().copied().flatten().and_then(Publication::revision).map(|revision| revision.id.to_string());
        Reading::new(ServiceIdentity { deployment, ..identity.clone() }, "route", at, route.attributes(route.entry), active.map(|service| available(at, service.is_some())))
    });
    let batches = exposition.map_err(|error| Report::new(&error).to_string());
    let scraped = match batches {
        Ok(text) => tokio::task::spawn_blocking(move || Traffic::from_scrape(prometheus::parse(&text, at, &Resource::default()))).await.map_err(|error| Report::new(&error).to_string()),
        Err(error) => Err(error),
    };
    let Traffic { mut routers, started, failure } = scraped.unwrap_or_else(|error| Traffic { failure: Some(error), ..Traffic::default() });
    let traffic = stated.iter().flat_map(|route| {
        let entries: &[Entry] = match route.entry {
            Entry::Private => &[Entry::Private],
            Entry::Edge | Entry::Public | Entry::Tls => &[Entry::Edge, Entry::Public, Entry::Tls],
        };
        entries
            .iter()
            .flat_map(|&entry| {
                let id = route.router(entry);
                let mut services = routers.remove(&id).unwrap_or_default();
                let current = loaded.as_ref().ok().and_then(|held| held.routed_service(&id));
                if let Some(service) = current {
                    services.entry(service.to_owned()).or_default();
                }
                let missing = (entry == route.entry && services.is_empty()).then(|| {
                    let reason = failure.as_ref().or_else(|| loaded.as_ref().err()).cloned().unwrap_or_else(|| "the route is not loaded".to_owned());
                    Reading::new(identity.clone(), "route-traffic", at, route.attributes(entry), Err(reason))
                });
                let failure = &failure;
                let reported = services.into_iter().map(move |(service, points)| {
                    let release = Publication::revision(&service);
                    let deployment = release.map(|revision| revision.id.to_string());
                    let attributes = route.attributes(entry).into_iter().chain([KeyValue::new(CONTAINER_ID, proxy.host.container.clone())]);
                    let metrics = match points.as_slice() {
                        [] if failure.is_some() => Vec::new(),
                        _ => requests(at, started.max(release.map(|revision| revision.at)), points),
                    };
                    Reading { failure: failure.clone(), ..Reading::new(ServiceIdentity { deployment, ..identity.clone() }, "route-traffic", at, attributes, Ok(metrics)) }
                });
                reported.chain(missing)
            })
            .collect::<Vec<_>>()
    });
    let expirations = certificates.map(|certificates| certificates.map_err(|error| Report::new(&error).to_string()));
    let validity = names.iter().filter_map(|name| {
        let result = expirations.as_ref()?.as_ref().map_err(Clone::clone).and_then(|held| held.get(name).copied().ok_or_else(|| format!("the ingress proxy reports no certificate for {name}")));
        Some(certificate(identity, name, at, result))
    });
    status.chain(traffic).chain(validity).collect()
}

fn requests(time: Timestamp, start: Option<Timestamp>, mut data_points: Vec<HistogramDataPoint>) -> Vec<Metric> {
    let count = |name, value| Series { time, start, name, unit: "{request}", instrument: Instrument::Counter }.point(number(value), []);
    let requests = data_points.iter().map(|point| point.count).sum();
    let errors = data_points.iter().filter(|point| text(&point.attributes, "code").is_some_and(|code| code.starts_with('5'))).map(|point| point.count).sum();
    let mut recorded = metrics([count("route.requests", requests), count("route.errors", errors)]);
    let began = start.filter(|start| *start <= time).map_or_default(unix_nanos);
    if data_points.is_empty() {
        data_points.push(HistogramDataPoint { time_unix_nano: unix_nanos(time), ..HistogramDataPoint::default() });
    }
    data_points.iter_mut().for_each(|point| point.start_time_unix_nano = point.start_time_unix_nano.max(began));
    recorded.push(Metric {
        name: "route.request.duration".to_owned(),
        unit: "s".to_owned(),
        data: Some(Data::Histogram(Histogram { aggregation_temporality: AggregationTemporality::Cumulative.into(), data_points })),
        ..Metric::default()
    });
    recorded
}

fn available(at: Timestamp, available: bool) -> Vec<Metric> {
    let series = Series { time: at, start: None, name: "route.up", unit: "1", instrument: Instrument::Gauge };
    metrics([series.point(number(available.into()), [])])
}

async fn edge_certificate(identity: &ServiceIdentity, host: &str, sampling: &Sampling) -> Reading {
    let at = Timestamp::now();
    let reading = async {
        let endpoint = format!("tls://{host}").parse::<reqwest::Url>().map_err(|source| source.to_string())?;
        let target = Target::try_from(endpoint).map_err(|source| source.to_string())?;
        let probe = ProbeIdentity {
            namespace: identity.namespace.as_deref().unwrap_or_default(),
            environment: identity.environment.as_deref().unwrap_or_default(),
            name: host,
            location: identity.host.as_deref().unwrap_or_default(),
        };
        let within = sampling.deadline().saturating_duration_since(tokio::time::Instant::now());
        let checked = Probe::new(probe, target, &[], within).map_err(|source| source.to_string())?.check().await;
        checked.certificate_expires.ok_or_else(|| checked.failure.map_or_else(|| "the endpoint returned no certificate expiry".to_owned(), |failure| failure.message))
    };
    certificate(identity, host, at, reading.await)
}

fn certificate(identity: &ServiceIdentity, host: &str, at: Timestamp, expiry: Result<Timestamp, String>) -> Reading {
    let validity = Series { time: at, start: None, name: "route.certificate.validity", unit: "s", instrument: Instrument::Gauge };
    let value = expiry.map(|expires| metrics([validity.point(Value::AsDouble(expires.duration_since(at).as_secs_f64()), [])]));
    Reading::new(identity.clone(), "certificate", at, [KeyValue::new(SERVER_ADDRESS, host.to_owned())], value)
}
