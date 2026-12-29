use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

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
use crate::{DeploymentError, FailureClass};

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
    failure: Option<Arc<DeploymentError>>,
}

impl Traffic {
    fn from_scrape(prometheus::Scrape { batch, refused }: prometheus::Scrape) -> Self {
        let failure = DeploymentError::all(refused.into_iter().map(|source| DeploymentError::foreign(FailureClass::Unavailable, source))).err();
        let process = batch.metrics().find(|(_, metric)| metric.name == "process_start_time_seconds");
        let started = process.and_then(|(_, metric)| {
            let seconds = points(metric).flat_map(Point::readings).find_map(|reading| reading.value)?;
            Timestamp::UNIX_EPOCH.checked_add(SignedDuration::try_from_secs_f64(seconds).ok()?).ok()
        });
        let failure = failure.or_else(|| started.is_none().then(|| DeploymentError::Reported("the proxy did not report when it started".to_owned()))).map(Arc::new);
        let mut observations = Self { started, failure, ..Self::default() };
        let Batch::Metrics(response) = batch else { return observations };
        let all = response.resource_metrics.into_iter().flat_map(|held| held.scope_metrics).flat_map(|held| held.metrics);
        let requests = all.filter(|metric| metric.name == "traefik_router_request_duration_seconds").filter_map(|metric| match metric.data? {
            Data::Histogram(histogram) => Some(histogram.data_points),
            _ => None,
        });
        let readings = requests.flatten().filter_map(|mut point| {
            let label = |name| text(&point.attributes, name)?.strip_suffix("@file").map(str::to_owned);
            let (router, service) = (label("router")?, label("service")?);
            point.attributes.retain(|attribute| !["router", "service"].contains(&attribute.key.as_str()));
            Some((router, service, point))
        });
        readings.for_each(|(router, service, point)| observations.routers.entry(router).or_default().entry(service).or_default().push(point));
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
            unavailable => {
                let observed = Timestamp::now();
                let reason = unavailable.err().map(Arc::new);
                let failure = reason.clone().unwrap_or_else(|| Arc::new(DeploymentError::Reported("the route has no running ingress proxy".to_owned())));
                let routes = stated.iter().flat_map(|route| {
                    let status = reason.clone().map_or_else(|| Ok(available(observed, false)), Err);
                    [
                        Reading::new(ingress.clone(), "route", observed, route.attributes(route.entry), status),
                        Reading::new(ingress.clone(), "route-traffic", observed, route.attributes(route.entry), Err(Arc::clone(&failure))),
                    ]
                });
                let certificates = local.iter().map(|host| certificate(&ingress, host, observed, Err(Arc::clone(&failure))));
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
    let loaded = loaded.map_err(Arc::new);
    let status = stated.iter().map(|route| {
        let active = loaded.as_ref().map(|held| held.routed_service(&route.router(route.entry))).map_err(Clone::clone);
        let deployment = active.as_ref().ok().copied().flatten().and_then(Publication::revision).map(|revision| revision.id.to_string());
        Reading::new(ServiceIdentity { deployment, ..identity.clone() }, "route", at, route.attributes(route.entry), active.map(|service| available(at, service.is_some())))
    });
    let scraped = match exposition {
        Ok(text) =>
            tokio::task::spawn_blocking(move || Traffic::from_scrape(prometheus::parse(&text, at, &Resource::default()))).await.map_err(|error| DeploymentError::foreign(FailureClass::Defect, error)),
        Err(error) => Err(error),
    };
    let Traffic { mut routers, started, failure } = scraped.unwrap_or_else(|error| Traffic { failure: Some(Arc::new(error)), ..Traffic::default() });
    let traffic = stated.iter().flat_map(|route| {
        let entries: &[Entry] = match route.entry {
            Entry::Private => &[Entry::Private],
            Entry::Edge | Entry::Public | Entry::Tls => &[Entry::Edge, Entry::Public, Entry::Tls],
        };
        entries
            .iter()
            .flat_map(|&entry| {
                let id = route.router(entry);
                let services = routers.remove(&id).unwrap_or_default();
                let current = loaded.as_ref().ok().and_then(|held| held.routed_service(&id));
                let idle = current.filter(|service| !services.contains_key(*service)).map(|service| (service.to_owned(), Vec::new()));
                let missing = (entry == route.entry && current.is_none() && services.is_empty()).then(|| {
                    let reason = failure.as_ref().or_else(|| loaded.as_ref().err()).cloned().unwrap_or_else(|| Arc::new(DeploymentError::Reported("the route is not loaded".to_owned())));
                    Reading::new(identity.clone(), "route-traffic", at, route.attributes(entry), Err(reason))
                });
                let failure = &failure;
                let reported = services.into_iter().chain(idle).map(move |(service, points)| {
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
    let expirations = certificates.map(|certificates| certificates.map_err(Arc::new));
    let validity = names.iter().filter_map(|name| {
        let result = expirations
            .as_ref()?
            .as_ref()
            .map_err(Arc::clone)
            .and_then(|held| held.get(name).copied().ok_or_else(|| Arc::new(DeploymentError::Reported(format!("the ingress proxy reports no certificate for {name}")))));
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
    data_points.resize_with(data_points.len().max(1), || HistogramDataPoint { time_unix_nano: unix_nanos(time), ..HistogramDataPoint::default() });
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
        let endpoint = format!("tls://{host}").parse::<reqwest::Url>().map_err(|source| DeploymentError::foreign(FailureClass::Refused, source))?;
        let target = Target::try_from(endpoint)?;
        let probe = ProbeIdentity {
            namespace: identity.namespace.as_deref().unwrap_or_default(),
            environment: identity.environment.as_deref().unwrap_or_default(),
            name: host,
            location: identity.host.as_deref().unwrap_or_default(),
        };
        let within = sampling.deadline().saturating_duration_since(tokio::time::Instant::now());
        let checked = Probe::new(probe, target, &[], within)?.check().await;
        checked.certificate_expires.ok_or_else(|| DeploymentError::Reported(checked.failure.map_or_else(|| "the endpoint returned no certificate expiry".to_owned(), |failure| failure.message)))
    };
    certificate(identity, host, at, reading.await.map_err(Arc::new))
}

fn certificate(identity: &ServiceIdentity, host: &str, at: Timestamp, expiry: Result<Timestamp, Arc<DeploymentError>>) -> Reading {
    let validity = Series { time: at, start: None, name: "route.certificate.validity", unit: "s", instrument: Instrument::Gauge };
    let value = expiry.map(|expires| metrics([validity.point(Value::AsDouble(expires.duration_since(at).as_secs_f64()), [])]));
    Reading::new(identity.clone(), "certificate", at, [KeyValue::new(SERVER_ADDRESS, host.to_owned())], value)
}
