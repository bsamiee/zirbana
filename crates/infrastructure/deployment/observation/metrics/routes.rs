use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use itertools::chain;
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value;
use opentelemetry_semantic_conventions::attribute::{CONTAINER_ID, HTTP_ROUTE, SERVER_ADDRESS};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use zirbana::environment::Environment;
use zirbana::route::Addressed;
use zirbana_docker::Docker;
use zirbana_monitoring::Probe;
use zirbana_monitoring::probes::{ProbeIdentity, Target};
use zirbana_reverse_proxy::traefik::{self, LoadedConfiguration, Traffic};
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::metrics::number;

use super::{Reading, Sampler, Subject, failures};
use crate::DeploymentError;
use crate::errors::class::FailureClass;
use crate::network::ingress::{self, Entry, Publication, running_proxy};
use crate::plan::inventory::each;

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
        let declared = routes.iter().filter_map(|declaration @ Addressed { address, route }| {
            let target = route.target.declared()?.to_string();
            Some(Self { host: address.fqdn.to_string(), path: route.path.as_ref().map(ToString::to_string), target, entry: ingress::entry(declaration, certified) })
        });
        declared.collect()
    }

    fn router(&self, entry: Entry) -> String { traefik::Route { entry_point: entry.point(), host: Some(&self.host), path: self.path.as_deref(), backends: Vec::new(), .. }.name() }

    const fn entries(&self) -> &'static [Entry] {
        match self.entry {
            Entry::Private => &[Entry::Private],
            Entry::Edge | Entry::Public | Entry::Tls => &[Entry::Edge, Entry::Public, Entry::Tls],
        }
    }
}

struct Ingress {
    identity: ServiceIdentity,
    container: Option<String>,
    loaded: Result<Option<LoadedConfiguration>, Arc<DeploymentError>>,
    traffic: Result<Traffic, Arc<DeploymentError>>,
    expirations: Result<BTreeMap<String, Timestamp>, Arc<DeploymentError>>,
}

impl Ingress {
    fn service(&self, router: &str) -> Option<&str> { self.loaded.as_ref().ok()?.as_ref()?.routed_service(router) }

    fn subject(&self, Route { host, path, target, .. }: &Route, entry: Entry, release: Option<String>) -> Subject {
        let attributes = [
            KeyValue::new(SERVER_ADDRESS, host.clone()),
            KeyValue::new(HTTP_ROUTE, path.clone().unwrap_or_else(|| "/".to_owned())),
            KeyValue::new("route.target", target.clone()),
            KeyValue::new("traefik.entry_point", <&str>::from(entry)),
        ];
        Subject::new(ServiceIdentity { deployment: release, ..self.identity.clone() }, attributes)
    }

    fn status(&self, route: &Route) -> Reading {
        let router = route.router(route.entry);
        let service = self.service(&router);
        let subject = self.subject(route, route.entry, service.and_then(|current| Publication::revision(&router, current)).map(|release| release.id.to_string()));
        subject.reading("route", self.loaded.as_ref().map(|_| subject.gauge("route.up", "1", number(service.is_some().into()))).map_err(Arc::clone))
    }

    fn traffic(&self, route: &Route) -> Vec<Reading> {
        let traffic = match &self.traffic {
            Ok(traffic) => traffic,
            Err(error) => return vec![self.subject(route, route.entry, None).failed("route-traffic", Arc::clone(error))],
        };
        let served = route.entries().iter().flat_map(|&entry| {
            let router = route.router(entry);
            let services = traffic.services(&router).chain(self.service(&router)).collect::<BTreeSet<_>>();
            let readings = services.into_iter().map(|service| {
                let release = Publication::revision(&router, service);
                let subject = self.subject(route, entry, release.map(|revision| revision.id.to_string()));
                let container = self.container.as_ref().map(|id| KeyValue::new(CONTAINER_ID, id.clone()));
                let subject = Subject { attributes: chain!(subject.attributes, container).collect(), ..subject };
                Reading { failure: failures(&traffic.failures), ..subject.measured("route-traffic", traffic.metrics(&router, service, release.map(|revision| revision.at))) }
            });
            readings.collect::<Vec<_>>()
        });
        served.collect()
    }

    fn certificate(&self, host: String) -> Reading {
        let expiry = self.expirations.as_ref().map_err(Arc::clone).and_then(|expirations| {
            let unreported = || Arc::new(DeploymentError::Reported(format!("the ingress proxy reports no certificate for {host}")));
            expirations.get(&host).copied().ok_or_else(unreported)
        });
        certificate(&self.identity, host, expiry)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Sampler<'_> {
    fn ingress_identity(&self) -> ServiceIdentity { ServiceIdentity { name: Some("ingress".to_owned()), ..self.identity.clone() } }

    pub(super) async fn ingress(&self, docker: &Docker, routes: &[Route]) -> Vec<Reading> {
        if routes.is_empty() {
            return Vec::new();
        }
        let certified = hosts(routes, Entry::Tls);
        let unread = |loaded, reason: Arc<DeploymentError>| (None, loaded, Err(Arc::clone(&reason)), Err(reason));
        let (container, loaded, traffic, expirations) = match self.sampling.within("locate the ingress proxy", running_proxy(docker, self.project)).await.map_err(Arc::new) {
            Ok(Some(proxy)) => {
                let (loaded, traffic, expirations) = tokio::join!(
                    self.sampling.within("read live ingress routes", proxy.loaded()),
                    self.sampling.within("scrape ingress metrics", proxy.traffic()),
                    self.sampling.within("read ingress certificates", proxy.certificate_expirations(&certified)),
                );
                (Some(proxy.host.id), loaded.map(Some).map_err(Arc::new), traffic.map_err(Arc::new), expirations.map_err(Arc::new))
            }
            Ok(None) => unread(Ok(None), Arc::new(DeploymentError::Reported("the route has no running ingress proxy".to_owned()))),
            Err(error) => unread(Err(Arc::clone(&error)), error),
        };
        let ingress = Ingress { identity: self.ingress_identity(), container, loaded, traffic, expirations };
        routes.iter().flat_map(|route| iter::once(ingress.status(route)).chain(ingress.traffic(route))).chain(certified.into_iter().map(|host| ingress.certificate(host))).collect()
    }

    pub(super) async fn edge_certificates(&self, routes: &[Route]) -> Vec<Reading> {
        let identity = self.ingress_identity();
        let probed = each(hosts(routes, Entry::Edge), self.sampling.parallel, async |host| {
            let probing = async {
                let endpoint = format!("tls://{host}").parse::<reqwest::Url>().map_err(|source| DeploymentError::foreign(FailureClass::Refused, source))?;
                let probe = ProbeIdentity {
                    namespace: identity.namespace.as_deref().unwrap_or_default(),
                    environment: identity.environment.as_deref().unwrap_or_default(),
                    name: &host,
                    location: identity.host.as_deref().unwrap_or_default(),
                };
                let within = self.sampling.deadline().saturating_duration_since(Instant::now());
                let checked = Probe::new(probe, Target::try_from(endpoint)?, &[], within)?.check().await;
                let unreported = || checked.failure.map_or_else(|| "the endpoint returned no certificate expiry".to_owned(), |failure| failure.message);
                checked.certificate_expires.ok_or_else(|| DeploymentError::Reported(unreported()))
            };
            let expiry = probing.await;
            certificate(&identity, host, expiry.map_err(Arc::new))
        });
        probed.await
    }
}

fn hosts(routes: &[Route], entry: Entry) -> BTreeSet<String> { routes.iter().filter(|route| route.entry == entry).map(|route| route.host.clone()).collect() }

fn certificate(identity: &ServiceIdentity, host: String, expiry: Result<Timestamp, Arc<DeploymentError>>) -> Reading {
    let subject = Subject::new(identity.clone(), [KeyValue::new(SERVER_ADDRESS, host)]);
    subject.reading("certificate", expiry.map(|expires| subject.gauge("route.certificate.validity", "s", Value::AsDouble(expires.duration_since(subject.observed).as_secs_f64()))))
}
