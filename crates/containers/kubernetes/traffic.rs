use core::iter;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::ops::ControlFlow;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use futures::{FutureExt, TryFutureExt};
use gateway_api::httproutes::HttpRoute;
use itertools::Itertools;
use k8s_openapi::api::core::v1::{Pod, Service, ServicePort, ServiceSpec};
use k8s_openapi::api::discovery::v1::{Endpoint, EndpointConditions, EndpointPort, EndpointSlice};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kube::ResourceExt;
use kube::api::{ListParams, Patch, PatchParams};
use kube::runtime::{WatchStreamExt, watcher};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::client::Namespace;
use crate::errors::{KubernetesError, ObjectName};
use crate::objects::{LIFECYCLE, delete, each, succeeding, until};
use crate::program::Protocol;
use crate::proposal::Finding;
use crate::routes::Route;

// --- [VALUES] --------------------------------------------------------------------------

const SERVICE: &str = "kubernetes.io/service-name";
const MANAGER: &str = "endpointslice.kubernetes.io/managed-by";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SERVICES]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum Backend {
    Service { name: String, port: NonZero<u16> },
    External { sockets: BTreeSet<SocketAddr>, protocol: Protocol },
}

impl Backend {
    pub const NOBODY: Self = Self::External { sockets: BTreeSet::new(), protocol: Protocol::Http1 };

    pub(crate) fn meets(&self, other: &Self) -> bool { self.service().is_some() && self.service() == other.service() || !self.sockets().is_disjoint(other.sockets()) }

    pub(crate) fn service(&self) -> Option<&str> {
        match self {
            Self::Service { name, .. } => Some(name),
            Self::External { .. } => None,
        }
    }

    const fn sockets(&self) -> &BTreeSet<SocketAddr> {
        match self {
            Self::Service { .. } => const { &BTreeSet::new() },
            Self::External { sockets, .. } => sockets,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StableService {
    pub origin: Origin,
    pub backend: Backend,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum Origin {
    Created { port: NonZero<u16> },
    Adopted { uid: String, selector: BTreeMap<String, String> },
}

// --- [TRAFFIC]

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Traffic {
    pub routes: BTreeMap<String, Route>,
    pub services: BTreeMap<String, StableService>,
}

impl Traffic {
    pub const fn is_empty(&self) -> bool { self.routes.is_empty() && self.services.is_empty() }

    fn versions(&self) -> BTreeSet<&str> {
        let routed = self.routes.values().flat_map(|route| route.split.values()).map(|share| &share.backend);
        routed.chain(self.services.values().map(|service| &service.backend)).filter_map(Backend::service).collect()
    }

    fn services(&self) -> BTreeMap<String, StableService> {
        let externals = self.routes.iter().flat_map(|(name, route)| route.externals(name));
        externals.chain(self.services.clone()).collect()
    }
}

impl FromIterator<Self> for Traffic {
    fn from_iter<T: IntoIterator<Item = Self>>(parts: T) -> Self {
        let joined = |all: Self, part: Self| Self { routes: iter::chain(all.routes, part.routes).collect(), services: iter::chain(all.services, part.services).collect() };
        parts.into_iter().reduce(joined).unwrap_or_default()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PUBLICATION]

impl Namespace {
    pub async fn publish(&self, former: &Traffic, next: &Traffic, deadline: Instant) -> Result<(), KubernetesError> {
        let (services, mut left) = (next.services(), former.services());
        left.retain(|name, _| !services.contains_key(name));
        each(&next.versions() - &former.versions(), |version| self.answering(version, deadline)).await?;

        let present = self.objects::<Service>().list(&ListParams::default()).await?.into_iter().map(|service| (service.name_any(), service)).collect::<BTreeMap<_, _>>();
        let changes = join_all(services.iter().map(|(name, service)| self.change(&present, name, service))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        each(services.iter().flat_map(|(name, service)| self.slices(name, present.get(name), &service.backend)), |slice| self.apply(slice).map_ok(drop)).await?;
        each(changes, |change| self.point(change).map_ok(drop)).await?;

        each(&next.routes, |(name, route)| self.lead(name, route, deadline)).await?;
        each(former.routes.keys().filter(|name| !next.routes.contains_key(*name)), |name| self.remove::<HttpRoute>(name)).await?;
        each(&left, |(name, service)| self.leave(&present, name, &service.origin, deadline)).await?;
        each(services.iter().filter(|(_, service)| service.backend.service().is_some()), |(name, _)| self.answering(name, deadline)).await?;
        self.detach(&left, &services).await
    }

    pub async fn leading(&self, backend: &Backend) -> Result<BTreeSet<ObjectName>, KubernetesError> {
        let slices = self.objects::<EndpointSlice>().list(&ListParams::default()).await?;
        let endpoints = slices.iter().filter_map(|slice| Some((slice.labels().get(SERVICE)?.as_str(), slice))).flat_map(|(service, slice)| sockets(slice).map(move |socket| (service, socket)));
        let endpoints = endpoints.into_grouping_map().collect::<BTreeSet<_>>();
        let version = backend.service();
        let reached = version.map_or(Some(backend.sockets()), |version| endpoints.get(version));
        let services = endpoints.iter().filter(|&(&service, sockets)| Some(service) != version && reached.is_some_and(|reached| !reached.is_disjoint(sockets)));
        let services = services.map(|(&service, _)| service).collect::<BTreeSet<_>>();
        let routes = self.visible::<HttpRoute>(&ListParams::default()).await?;
        let is_leading = |route: &&HttpRoute| {
            let mut backends = route.spec.rules.iter().flatten().flat_map(|rule| rule.backend_refs.iter().flatten()).map(|backend| backend.name.as_str());
            backends.any(|service| Some(service) == version || services.contains(service))
        };
        let routed = routes.iter().filter(is_leading).map(|route| ObjectName::of::<HttpRoute>(route.name_any()));
        Ok(routed.chain(services.iter().map(|service| ObjectName::of::<Service>(*service))).collect())
    }
}

// --- [CHANGES]

impl Namespace {
    async fn change(&self, present: &BTreeMap<String, Service>, name: &str, StableService { origin, backend }: &StableService) -> Result<(Service, bool), KubernetesError> {
        let (object, current) = (ObjectName::of::<Service>(name), present.get(name));
        let (selector, target) = target(present, name, backend)?;
        match (origin, current) {
            (Origin::Created { port }, current) if current.is_none_or(|current| self.owner.owns(current.metadata.labels.as_ref())) => {
                let spec = ServiceSpec {
                    ip_family_policy: Some("PreferDualStack".to_owned()),
                    ports: Some(vec![ServicePort { name: None, node_port: None, port: port.get().into(), ..target }]),
                    selector: Some(selector),
                    ..ServiceSpec::default()
                };
                let metadata = ObjectMeta { labels: Some(self.owner.labels()), name: Some(object.name), ..ObjectMeta::default() };
                Ok((succeeding(Service { metadata, spec: Some(spec), status: None }, current.cloned()), true))
            }
            (Origin::Adopted { uid, selector: former }, Some(current)) if current.metadata.uid.as_ref() == Some(uid) => {
                self.require_ports(name, current, backend, &selector).await?;
                Ok(selecting(current, selector, former))
            }
            (Origin::Created { .. }, _) => Err(KubernetesError::Foreign { object }),
            (Origin::Adopted { .. }, _) => Err(KubernetesError::Replaced { object }),
        }
    }

    async fn point(&self, (service, force): (Service, bool)) -> Result<Service, KubernetesError> {
        let object = ObjectName::of::<Service>(service.name_any());
        let params = PatchParams { force, ..PatchParams::apply(&self.owner.field_manager()).validation_strict() };
        self.objects::<Service>().patch(&object.name, &params, &Patch::Apply(service)).await.map_err(|failure| match KubernetesError::from(failure) {
            KubernetesError::Status(status) if status.details.iter().flat_map(|details| &details.causes).any(|cause| cause.reason == "FieldManagerConflict") =>
                KubernetesError::Exists { object, reason: status.message },
            failure => failure,
        })
    }

    async fn require_ports(&self, name: &str, service: &Service, backend: &Backend, selector: &BTreeMap<String, String>) -> Result<(), KubernetesError> {
        let Some(version) = backend.service() else {
            let leads = backend.sockets().is_empty() || ports(service).exactly_one().is_ok();
            return leads.ok_or_else(|| refused(name, "it needs exactly one port to lead to a program outside the cluster".to_owned()));
        };
        let pods = self.objects::<Pod>().list(&ListParams::default().labels_from(&selector.clone().into_iter().collect())).await?;
        let containers = pods.iter().filter_map(|pod| pod.spec.as_ref()).flat_map(|spec| &spec.containers);
        let declared = containers.flat_map(|container| container.ports.iter().flatten()).collect::<Vec<_>>();
        let is_declared = |port: &ServicePort| {
            declared.iter().any(|declared| match &port.target_port {
                Some(IntOrString::String(target)) => declared.name.as_ref() == Some(target),
                Some(IntOrString::Int(target)) => declared.container_port == *target,
                None => declared.container_port == port.port,
            })
        };
        let unanswered = ports(service).find(|port| !is_declared(port));
        unanswered.map_or(Ok(()), |port| Err(refused(name, format!("`{version}` does not answer where its port {} leads", port.port))))
    }
}

fn selecting(current: &Service, selector: BTreeMap<String, String>, former: &BTreeMap<String, String>) -> (Service, bool) {
    let metadata = ObjectMeta { name: current.metadata.name.clone(), resource_version: current.resource_version(), ..ObjectMeta::default() };
    let service = Service { metadata, spec: Some(ServiceSpec { selector: Some(selector), ..ServiceSpec::default() }), status: None };
    (service, current.spec.as_ref().and_then(|spec| spec.selector.as_ref()) == Some(former))
}

fn target(present: &BTreeMap<String, Service>, name: &str, backend: &Backend) -> Result<(BTreeMap<String, String>, ServicePort), KubernetesError> {
    let (version, port) = match backend {
        Backend::Service { name, port } => (name, i32::from(port.get())),
        Backend::External { protocol, .. } => {
            let nobody = [(SERVICE.to_owned(), name.to_owned())].into();
            return Ok((nobody, ServicePort { app_protocol: protocol.stated(), protocol: Some("TCP".to_owned()), ..ServicePort::default() }));
        }
    };
    let service = present.get(version).ok_or_else(|| KubernetesError::Absent { object: ObjectName::of::<Service>(version) })?;
    let declared = ports(service).find(|declared| declared.port == port).ok_or_else(|| refused(name, format!("`{version}` does not answer at port {port}")))?;
    Ok((selected(service)?, declared.clone()))
}

fn ports(service: &Service) -> impl Iterator<Item = &ServicePort> { service.spec.iter().flat_map(|spec| spec.ports.iter().flatten()) }

fn selected(service: &Service) -> Result<BTreeMap<String, String>, KubernetesError> {
    let spec = service.spec.as_ref().filter(|spec| spec.type_.as_deref() != Some("ExternalName"));
    let selector = spec.and_then(|spec| spec.selector.clone()).filter(|selector| !selector.is_empty());
    selector.ok_or_else(|| refused(&service.name_any(), "it selects no pods, so nobody can lead it by its selector".to_owned()))
}

fn refused(service: &str, reason: String) -> KubernetesError { KubernetesError::Refused { object: ObjectName::of::<Service>(service), reason } }

// --- [ADOPTION]

impl Namespace {
    pub async fn adoption(&self, service: &str) -> Result<Origin, KubernetesError> {
        let current = self.objects::<Service>().get(service).await?;
        let ours = format!("{}:", self.owner.manager);
        let is_led = current.managed_fields().iter().any(|entry| entry.manager.as_ref().is_some_and(|manager| manager.starts_with(&ours)));
        let led = || KubernetesError::Exists { object: ObjectName::of::<Service>(service), reason: "this field manager leads it already, and nobody knows where it led before".to_owned() };
        (!is_led).ok_or_else(led)?;
        Ok(Origin::Adopted { uid: current.uid().unwrap_or_default(), selector: selected(&current)? })
    }

    async fn leave(&self, present: &BTreeMap<String, Service>, name: &str, origin: &Origin, deadline: Instant) -> Result<(), KubernetesError> {
        let Origin::Adopted { uid, selector } = origin else { return self.remove::<Service>(name).await };
        let manager = Some(self.owner.field_manager());
        let led = present.get(name).filter(|current| current.metadata.uid.as_ref() == Some(uid) && current.managed_fields().iter().any(|entry| entry.manager == manager));
        let Some(current) = led else { return Ok(()) };
        let ObjectMeta { managed_fields, resource_version, .. } = self.point(selecting(current, selector.clone(), selector)).await?.metadata;
        let others = managed_fields.into_iter().flatten().filter(|entry| entry.manager != manager).collect();
        let metadata = ObjectMeta { managed_fields: Some(others), resource_version, ..ObjectMeta::default() };
        self.objects::<Service>().patch(name, &PatchParams::default(), &Patch::Merge(Service { metadata, spec: None, status: None })).await?;
        match self.answering(name, deadline).await {
            Err(KubernetesError::Pending { .. }) => Ok(()),
            answered => answered,
        }
    }
}

// --- [ENDPOINTS]

impl Namespace {
    pub async fn propose_external(&self, service: &str, port: NonZero<u16>) -> Result<Vec<Finding>, KubernetesError> {
        const EXAMPLE: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
        let socket = SocketAddr::from((EXAMPLE, port.get()));
        let backend = Backend::External { sockets: BTreeSet::from([socket]), protocol: Protocol::Http1 };
        Finding::all(self.slices(service, None, &backend).map(|slice| self.rehearse(slice, &LIFECYCLE).boxed())).await
    }

    async fn answering(&self, service: &str, deadline: Instant) -> Result<(), KubernetesError> {
        let pods = watcher::Config::default().labels(&format!("{SERVICE}={service},{MANAGER}!={}", self.owner.manager));
        let slices = watcher(self.objects::<EndpointSlice>(), pods);
        until(ObjectName::of::<Service>(service), deadline, slices.default_backoff().applied_objects(), |slice| {
            let is_ready = slice.endpoints.iter().flatten().any(|endpoint| endpoint.conditions.as_ref().and_then(|conditions| conditions.ready) != Some(false));
            if is_ready { ControlFlow::Break(Ok(())) } else { ControlFlow::Continue("none of its pods is ready".to_owned()) }
        })
        .await
    }

    async fn detach(&self, former: &BTreeMap<String, StableService>, next: &BTreeMap<String, StableService>) -> Result<(), KubernetesError> {
        let attached = next.iter().flat_map(|(name, service)| service.backend.sockets().iter().map(move |socket| slice(name, socket))).collect::<BTreeSet<_>>();
        let slices = self.list::<EndpointSlice>(Some(&format!("{MANAGER}={}", self.owner.manager))).await?;
        let is_published = |slice: &EndpointSlice| slice.labels().get(SERVICE).is_some_and(|service| former.contains_key(service) || next.contains_key(service));
        let left = slices.iter().filter(|slice| is_published(slice) && !attached.contains(&slice.name_any()));
        each(left, async |slice| delete(&self.objects::<EndpointSlice>(), &slice.name_any(), &slice.uid().unwrap_or_default()).await).await
    }

    fn slices(&self, service: &str, current: Option<&Service>, backend: &Backend) -> impl Iterator<Item = EndpointSlice> {
        let port = current.and_then(|current| ports(current).next()?.name.as_ref());
        backend.sockets().iter().map(move |socket| {
            let conditions = EndpointConditions { ready: Some(true), ..EndpointConditions::default() };
            let labels = [(SERVICE, service), (MANAGER, self.owner.manager.as_str())].map(|(key, value)| (key.to_owned(), value.to_owned()));
            EndpointSlice {
                address_type: if socket.is_ipv6() { "IPv6" } else { "IPv4" }.to_owned(),
                endpoints: Some(vec![Endpoint { addresses: vec![socket.ip().to_string()], conditions: Some(conditions), ..Endpoint::default() }]),
                metadata: ObjectMeta { labels: Some(labels.into()), name: Some(slice(service, socket)), ..ObjectMeta::default() },
                ports: Some(vec![EndpointPort { name: port.cloned(), port: Some(socket.port().into()), ..EndpointPort::default() }]),
            }
        })
    }
}

fn sockets(slice: &EndpointSlice) -> impl Iterator<Item = SocketAddr> {
    let ports = slice.ports.iter().flatten().filter_map(|port| u16::try_from(port.port?).ok());
    let addresses = slice.endpoints.iter().flatten().flat_map(|endpoint| &endpoint.addresses).filter_map(|address| address.parse::<IpAddr>().ok());
    addresses.cartesian_product(ports).map(SocketAddr::from)
}

fn slice(service: &str, socket: &SocketAddr) -> String { format!("{service}-{}-{}", socket.ip().to_string().replace([':', '.'], "-"), socket.port()) }
