use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Itertools, chain};
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_semantic_conventions::attribute::{CONTAINER_ID, HTTP_ROUTE, SERVER_ADDRESS, URL_SCHEME};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use zirbana::environment::Environment;
use zirbana::names::Hostname;
use zirbana::route::Addressed;
use zirbana_docker::ProjectClient;
use zirbana_monitoring::Probe;
use zirbana_monitoring::probes::{ProbeIdentity, Target, Validity};
use zirbana_reverse_proxy::traefik::{self, Certificates, Http, LoadedConfiguration, Traffic};
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::metrics::{Instrument, number};

use super::{Reading, Sampler, Source, Subject, failures};
use crate::host::each;
use crate::network::ingress::{Entry, LedRoute, running_proxy};
use crate::state::work::routes::Publication;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Route {
    host: Hostname,
    path: Option<String>,
    target: String,
    entry: Entry,
}

impl Route {
    pub(super) fn declared<'route>(environment: &Environment, routes: impl IntoIterator<Item = &'route Addressed>) -> Vec<Self> {
        let declared = routes.into_iter().filter_map(|declaration @ Addressed { hostname, route, .. }| {
            let target = route.target.declared()?.to_string();
            Some(Self { host: hostname.clone(), path: route.path.as_ref().map(ToString::to_string), target, entry: LedRoute::from(declaration).entry(environment.ingress.as_ref()) })
        });
        declared.collect()
    }

    fn router(&self, entry: Entry) -> String {
        let http = Http { host: Some(self.host.to_string()), path: self.path.clone(), .. };
        traefik::Route { entry_point: entry.point().into(), http: Some(http), revisions: BTreeMap::new() }.name()
    }

    const fn entries(&self) -> &'static [Entry] {
        match self.entry {
            Entry::Private | Entry::PrivateTls => &[Entry::PrivateTls],
            Entry::Edge | Entry::Public | Entry::Tls => &[Entry::Edge, Entry::Public, Entry::Tls],
        }
    }
}

struct Ingress {
    identity: ServiceIdentity,
    container: Option<String>,
    loaded: Result<LoadedConfiguration, DeploymentError>,
    traffic: Result<Traffic, DeploymentError>,
    certificates: Result<Certificates, DeploymentError>,
}

impl Ingress {
    fn is_enabled(&self, router: &str) -> bool { self.loaded.as_ref().is_ok_and(|loaded| loaded.is_enabled(router)) }

    fn revisions(&self, router: &str) -> BTreeSet<&str> { self.loaded.as_ref().map_or_default(|loaded| loaded.revisions(router)) }

    fn subject(&self, Route { host, path, target, .. }: &Route, entry: Entry, release: Option<String>) -> Subject {
        let attributes = [
            KeyValue::new(SERVER_ADDRESS, host.to_string()),
            KeyValue::new(HTTP_ROUTE, path.clone().unwrap_or_else(|| "/".to_owned())),
            KeyValue::new("route.target", target.clone()),
            KeyValue::new("traefik.entry_point", <&str>::from(entry)),
        ];
        Subject::new(ServiceIdentity { deployment: release, ..self.identity.clone() }, attributes)
    }

    fn status(&self, route: &Route) -> Reading {
        let router = route.router(route.entry);
        let release = self.revisions(&router).into_iter().exactly_one().ok().and_then(Publication::revision);
        let subject = self.subject(route, route.entry, release.map(|release| release.id.to_string()));
        subject.reading(
            Source::Route,
            self.loaded.as_ref().map(|_| subject.metrics([("route.up", "1", Instrument::Gauge, Some(number(self.is_enabled(&router).into())))])).map_err(DeploymentError::clone),
        )
    }

    fn traffic(&self, route: &Route) -> Vec<Reading> {
        let traffic = match &self.traffic {
            Ok(traffic) => traffic,
            Err(failure) => return vec![self.subject(route, route.entry, None).failed(Source::RouteTraffic, failure.clone())],
        };
        let served = route.entries().iter().flat_map(|&entry| {
            let router = route.router(entry);
            let revisions = &traffic.revisions(&router) | &self.revisions(&router);
            let reading = |release: Option<String>, own: Option<KeyValue>, metrics: Vec<_>| {
                let subject = self.subject(route, entry, release);
                let container = self.container.as_ref().map(|id| KeyValue::new(CONTAINER_ID, id.clone()));
                let subject = Subject { attributes: chain!(subject.attributes, container, own).collect(), ..subject };
                Reading { failure: failures(&traffic.failures), ..subject.measured(Source::RouteTraffic, metrics) }
            };
            let scheme = KeyValue::new(URL_SCHEME, entry.point().scheme());
            let is_routed = self.is_enabled(&router) || !revisions.is_empty();
            let received = is_routed.then(|| reading(None, Some(scheme), traffic.route(&router)));
            let forwarded = revisions.iter().filter_map(|label| {
                let release = Publication::revision(label);
                let requests = traffic.revision(&router, label, release.map(|revision| revision.at))?;
                Some(reading(release.map(|revision| revision.id.to_string()), None, vec![requests]))
            });
            received.into_iter().chain(forwarded).collect::<Vec<_>>()
        });
        served.collect()
    }

    fn certificate(&self, host: String) -> Reading {
        let expiry = self.certificates.as_ref().map_err(DeploymentError::clone).and_then(|certificates| {
            let unreported = || DeploymentError::reported(FailureClass::Unavailable, format!("the ingress proxy reports no certificate for {host}"));
            let served = host.parse().ok().and_then(|name| certificates.served(&name));
            served.map(|certificate| Validity { from: certificate.not_before, until: certificate.not_after }).ok_or_else(unreported)
        });
        certificate(&self.identity, host, expiry)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Sampler<'_> {
    fn ingress_identity(&self) -> ServiceIdentity { ServiceIdentity { name: Some("ingress".to_owned()), ..self.identity.clone() } }

    pub(super) async fn ingress(&self, docker: &ProjectClient, routes: &[Route]) -> Vec<Reading> {
        if routes.is_empty() {
            return Vec::new();
        }
        let certified = &hosts(routes, Entry::Tls) | &hosts(routes, Entry::PrivateTls);
        let unread = |loaded, reason: DeploymentError| (None, loaded, Err(reason.clone()), Err(reason));
        let (container, loaded, traffic, certificates) = match self.within(Source::Route, running_proxy(docker, &self.entrance)).await {
            Ok(Some(proxy)) => {
                let (loaded, traffic, certificates) =
                    tokio::join!(self.within(Source::Route, proxy.loaded()), self.within(Source::RouteTraffic, proxy.traffic()), self.within(Source::Certificate, proxy.certificates()));
                (Some(proxy.host.id), loaded, traffic, certificates)
            }
            Ok(None) => unread(Ok(LoadedConfiguration::default()), DeploymentError::reported(FailureClass::Unavailable, "the route has no running ingress proxy")),
            Err(failure) => unread(Err(failure.clone()), failure),
        };
        let ingress = Ingress { identity: self.ingress_identity(), container, loaded, traffic, certificates };
        routes.iter().flat_map(|route| iter::once(ingress.status(route)).chain(ingress.traffic(route))).chain(certified.into_iter().map(|host| ingress.certificate(host))).collect()
    }

    pub(super) async fn edge_certificates(&self, routes: &[Route]) -> Vec<Reading> {
        let identity = self.ingress_identity();
        let named = routes.iter().filter(|route| route.host.wildcard_domain().is_none());
        let probed = each(hosts(named, Entry::Edge), self.parallel, async |host| {
            let probing = async {
                let endpoint = format!("tls://{host}").parse::<reqwest::Url>().map_err(|source| DeploymentError::reported(FailureClass::Refused, source))?;
                let [namespace, environment, location] = [&identity.namespace, &identity.environment, &identity.host].map(|part| part.as_deref().unwrap_or_default());
                let within = self.deadline().saturating_duration_since(Instant::now());
                let checked = Probe::new(ProbeIdentity { namespace, environment, name: &host, location }, Target::try_from(endpoint)?, &[], within)?.check().await;
                let unreported = || checked.failure.map_or_else(|| "the endpoint returned no certificate expiry".to_owned(), |failure| failure.message);
                checked.certificate.ok_or_else(|| DeploymentError::reported(FailureClass::Unavailable, unreported()))
            };
            let expiry = probing.await;
            certificate(&identity, host, expiry)
        });
        probed.await
    }
}

fn hosts<'route>(routes: impl IntoIterator<Item = &'route Route>, entry: Entry) -> BTreeSet<String> {
    routes.into_iter().filter(|route| route.entry == entry).map(|route| route.host.to_string()).collect()
}

fn certificate(identity: &ServiceIdentity, host: String, validity: Result<Validity, DeploymentError>) -> Reading {
    let subject = Subject::new(identity.clone(), [KeyValue::new(SERVER_ADDRESS, host)]);
    let measured = validity.map(|validity| {
        subject.metrics([
            ("route.certificate.validity", "s", Instrument::Gauge, Some(Value::AsDouble(validity.until.duration_since(subject.observed).as_secs_f64()))),
            ("route.certificate.remaining", "1", Instrument::Gauge, Some(Value::AsDouble(validity.left(subject.observed)))),
        ])
    });
    subject.reading(Source::Certificate, measured)
}
