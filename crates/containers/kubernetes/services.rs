use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::ops::ControlFlow;
use std::collections::{BTreeMap, BTreeSet};

use futures::{FutureExt, TryFutureExt};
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
use crate::objects::{delete, each, succeeding, until};
use crate::program::Protocol;
use crate::proposal::Finding;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SERVICE: &str = "kubernetes.io/service-name";
const MANAGER: &str = "endpointslice.kubernetes.io/managed-by";

// --- [TYPES] ---------------------------------------------------------------------------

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

    pub(crate) const fn sockets(&self) -> &BTreeSet<SocketAddr> {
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

pub(crate) struct Change {
    slices: Vec<EndpointSlice>,
    service: Service,
    force: bool,
}

impl Change {
    fn selecting(current: &Service, selector: BTreeMap<String, String>, former: &BTreeMap<String, String>) -> Self {
        let metadata = ObjectMeta { name: current.metadata.name.clone(), resource_version: current.resource_version(), ..ObjectMeta::default() };
        let service = Service { metadata, spec: Some(ServiceSpec { selector: Some(selector), ..ServiceSpec::default() }), status: None };
        Self { slices: Vec::new(), service, force: current.spec.as_ref().and_then(|spec| spec.selector.as_ref()) == Some(former) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CHANGES]

impl Namespace {
    pub(crate) async fn change(&self, present: &BTreeMap<String, Service>, name: &str, StableService { origin, backend }: &StableService) -> Result<Change, KubernetesError> {
        let (object, current) = (ObjectName::of::<Service>(name), present.get(name));
        let (selector, target) = target(present, name, backend)?;
        let change = match (origin, current) {
            (Origin::Created { port }, current) if current.is_none_or(|current| self.owner.owns(current.metadata.labels.as_ref())) => {
                let spec = ServiceSpec {
                    ip_family_policy: Some("PreferDualStack".to_owned()),
                    ports: Some(vec![ServicePort { name: None, node_port: None, port: port.get().into(), ..target }]),
                    selector: Some(selector),
                    ..ServiceSpec::default()
                };
                let metadata = ObjectMeta { labels: Some(self.owner.labels()), name: Some(object.name), ..ObjectMeta::default() };
                Change { slices: Vec::new(), service: succeeding(Service { metadata, spec: Some(spec), status: None }, current.cloned()), force: true }
            }
            (Origin::Adopted { uid, selector: former }, Some(current)) if current.metadata.uid.as_ref() == Some(uid) => {
                self.require_ports(name, current, backend, &selector).await?;
                Change::selecting(current, selector, former)
            }
            (Origin::Created { .. }, _) => return Err(KubernetesError::Foreign { object }),
            (Origin::Adopted { .. }, _) => return Err(KubernetesError::Replaced { object }),
        };
        let port = current.and_then(|current| ports(current).next()?.name.as_deref());
        Ok(Change { slices: self.slices(name, port, backend), ..change })
    }

    pub(crate) async fn point(&self, Change { slices, service, force }: Change) -> Result<Service, KubernetesError> {
        each(slices, |slice| self.apply(slice).map_ok(drop)).await?;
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
        let ours = format!("{}:", self.owner.manager());
        let is_led = current.managed_fields().iter().any(|entry| entry.manager.as_ref().is_some_and(|manager| manager.starts_with(&ours)));
        let led = || KubernetesError::Exists { object: ObjectName::of::<Service>(service), reason: "this field manager leads it already, and nobody knows where it led before".to_owned() };
        (!is_led).ok_or_else(led)?;
        Ok(Origin::Adopted { uid: current.uid().unwrap_or_default(), selector: selected(&current)? })
    }

    pub(crate) async fn give_back(&self, present: &BTreeMap<String, Service>, name: &str, origin: &Origin, deadline: Instant) -> Result<(), KubernetesError> {
        let (Origin::Adopted { uid, selector }, Some(current)) = (origin, present.get(name)) else { return Ok(()) };
        let manager = Some(self.owner.field_manager());
        let is_led = current.metadata.uid.as_ref() == Some(uid) && current.managed_fields().iter().any(|entry| entry.manager == manager);
        if !is_led {
            return Ok(());
        }
        let ObjectMeta { managed_fields, resource_version, .. } = self.point(Change::selecting(current, selector.clone(), selector)).await?.metadata;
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
        let (selection, name) = (ListParams::default().labels(&format!("{SERVICE}={service}")), slice(service, &socket));
        let attaching = self.slices(service, None, &backend).into_iter().map(|slice| self.rehearse(slice).boxed());
        Finding::all(attaching.chain([self.rehearse_watch::<EndpointSlice>(&selection).boxed(), self.rehearse_end::<EndpointSlice>(&name).boxed()])).await
    }

    pub(crate) async fn answering(&self, service: &str, deadline: Instant) -> Result<(), KubernetesError> {
        let pods = watcher::Config::default().labels(&format!("{SERVICE}={service},{MANAGER}!={}", self.owner.manager()));
        let slices = watcher(self.objects::<EndpointSlice>(), pods);
        until(ObjectName::of::<Service>(service), deadline, slices.default_backoff().applied_objects(), |slice| {
            let is_ready = slice.endpoints.iter().flatten().any(|endpoint| endpoint.conditions.as_ref().and_then(|conditions| conditions.ready) != Some(false));
            if is_ready { ControlFlow::Break(Ok(())) } else { ControlFlow::Continue("none of its pods is ready".to_owned()) }
        })
        .await
    }

    pub(crate) async fn detach(&self, former: &BTreeMap<String, StableService>, next: &BTreeMap<String, StableService>) -> Result<(), KubernetesError> {
        let attached = next.iter().flat_map(|(name, service)| service.backend.sockets().iter().map(move |socket| slice(name, socket))).collect::<BTreeSet<_>>();
        let slices = self.list::<EndpointSlice>(&format!("{MANAGER}={}", self.owner.manager())).await?;
        let is_published = |slice: &EndpointSlice| slice.labels().get(SERVICE).is_some_and(|service| former.contains_key(service) || next.contains_key(service));
        let left = slices.iter().filter(|slice| is_published(slice) && !attached.contains(&slice.name_any()));
        each(left, async |slice| delete(&self.objects::<EndpointSlice>(), &slice.name_any(), &slice.uid().unwrap_or_default()).await).await
    }

    fn slices(&self, service: &str, port: Option<&str>, backend: &Backend) -> Vec<EndpointSlice> {
        let slices = backend.sockets().iter().into_group_map_by(|socket| slice(service, socket)).into_iter().filter_map(|(name, sockets)| {
            let first = sockets.first()?;
            let conditions = EndpointConditions { ready: Some(true), ..EndpointConditions::default() };
            let endpoints = sockets.iter().map(|socket| Endpoint { addresses: vec![socket.ip().to_string()], conditions: Some(conditions.clone()), ..Endpoint::default() });
            let labels = [(SERVICE, service), (MANAGER, self.owner.manager())].map(|(key, value)| (key.to_owned(), value.to_owned()));
            Some(EndpointSlice {
                address_type: if first.is_ipv6() { "IPv6" } else { "IPv4" }.to_owned(),
                endpoints: Some(endpoints.collect()),
                metadata: ObjectMeta { labels: Some(labels.into()), name: Some(name), ..ObjectMeta::default() },
                ports: Some(vec![EndpointPort { name: port.map(str::to_owned), port: Some(first.port().into()), ..EndpointPort::default() }]),
            })
        });
        slices.collect()
    }
}

pub(crate) fn sockets(slice: &EndpointSlice) -> impl Iterator<Item = SocketAddr> {
    let ports = slice.ports.iter().flatten().filter_map(|port| u16::try_from(port.port?).ok());
    let addresses = slice.endpoints.iter().flatten().flat_map(|endpoint| &endpoint.addresses).filter_map(|address| address.parse::<IpAddr>().ok());
    addresses.cartesian_product(ports).map(SocketAddr::from)
}

fn slice(service: &str, socket: &SocketAddr) -> String { format!("{service}-{}-{}", if socket.is_ipv6() { "ipv6" } else { "ipv4" }, socket.port()) }
