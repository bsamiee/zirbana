use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::ops::ControlFlow;
use std::collections::{BTreeMap, BTreeSet};

use futures::FutureExt;
use futures::future::join_all;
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
use crate::objects::until;
use crate::program::Protocol;
use crate::proposal::Finding;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum Backend {
    Service { name: String, port: NonZero<u16> },
    External { sockets: BTreeSet<SocketAddr>, protocol: Protocol },
}

impl Backend {
    pub const NOBODY: Self = Self::External { sockets: BTreeSet::new(), protocol: Protocol::Http1 };

    pub(crate) fn meets(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Service { name, .. }, Self::Service { name: other, .. }) => name == other,
            (Self::External { sockets, .. }, Self::External { sockets: others, .. }) => !sockets.is_disjoint(others),
            (Self::Service { .. }, Self::External { .. }) | (Self::External { .. }, Self::Service { .. }) => false,
        }
    }

    pub(crate) fn service(&self) -> Option<&str> {
        match self {
            Self::Service { name, .. } => Some(name),
            Self::External { .. } => None,
        }
    }

    fn sockets(&self) -> impl Iterator<Item = &SocketAddr> {
        let sockets = match self {
            Self::Service { .. } => None,
            Self::External { sockets, .. } => Some(sockets),
        };
        sockets.into_iter().flatten()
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
    Adopted(Adoption),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Adoption {
    pub uid: String,
    pub selector: BTreeMap<String, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Namespace {
    pub(crate) async fn point(&self, name: &str, StableService { origin, backend }: &StableService) -> Result<(), KubernetesError> {
        let (selector, target) = self.target(name, backend).await?;
        match origin {
            Origin::Created { port } => {
                self.attach(name, None, backend).await?;
                let spec = ServiceSpec {
                    ip_family_policy: Some("PreferDualStack".to_owned()),
                    ports: Some(vec![ServicePort { name: None, node_port: None, port: port.get().into(), ..target }]),
                    selector: Some(selector),
                    ..ServiceSpec::default()
                };
                self.apply(Service { metadata: ObjectMeta { name: Some(name.to_owned()), ..ObjectMeta::default() }, spec: Some(spec), status: None }).await.map(drop)
            }
            Origin::Adopted(adoption) => {
                let current = self.adopted(name, adoption).await?.ok_or_else(|| replaced(name))?;
                self.attach(name, ports(&current).next().and_then(|port| port.name.as_deref()), backend).await?;
                self.select(&current, selector, adoption).await.map(drop)
            }
        }
    }

    async fn target(&self, service: &str, backend: &Backend) -> Result<(BTreeMap<String, String>, ServicePort), KubernetesError> {
        let (name, port) = match backend {
            Backend::Service { name, port } => (name, port),
            Backend::External { protocol, .. } => {
                let nobody = [(SERVICE.to_owned(), service.to_owned())].into();
                return Ok((nobody, ServicePort { app_protocol: protocol.stated(), protocol: Some("TCP".to_owned()), ..ServicePort::default() }));
            }
        };
        let version = self.objects::<Service>().get_opt(name).await?.and_then(|version| version.spec).ok_or_else(|| KubernetesError::Absent { object: ObjectName::of::<Service>(name) })?;
        let declared = version.ports.into_iter().flatten().find(|declared| declared.port == i32::from(port.get()));
        let declared = declared.ok_or_else(|| KubernetesError::Unanswered { service: service.to_owned(), version: name.clone(), port: port.get().into() })?;
        let selector = version.selector.filter(|selector| !selector.is_empty()).ok_or_else(|| KubernetesError::Selectorless { service: name.clone() })?;
        Ok((selector, declared))
    }

    pub(crate) async fn withdraw(&self, name: &str, origin: &Origin, deadline: Instant) -> Result<(), KubernetesError> {
        match origin {
            Origin::Created { .. } => self.remove::<Service>(name).await?,
            Origin::Adopted(adoption) => self.give_back(name, adoption, deadline).await?,
        }
        self.detach(name, &Backend::NOBODY, deadline).await
    }
}

fn ports(service: &Service) -> impl Iterator<Item = &ServicePort> { service.spec.iter().flat_map(|spec| spec.ports.iter().flatten()) }

// --- [ADOPTION]

impl Namespace {
    pub async fn adoption(&self, service: &str) -> Result<Adoption, KubernetesError> {
        let current = self.objects::<Service>().get(service).await?;
        let ours = format!("{}:", self.owner.manager());
        if current.managed_fields().iter().any(|entry| entry.manager.as_ref().is_some_and(|manager| manager.starts_with(&ours))) {
            return Err(KubernetesError::Adopted { service: service.to_owned() });
        }
        let spec = current.spec.filter(|spec| spec.type_.as_deref() != Some("ExternalName"));
        let selector = spec.and_then(|spec| spec.selector).filter(|selector| !selector.is_empty());
        let selector = selector.ok_or_else(|| KubernetesError::Selectorless { service: service.to_owned() })?;
        Ok(Adoption { uid: current.metadata.uid.unwrap_or_default(), selector })
    }

    pub(crate) async fn require_ports(&self, name: &str, StableService { origin, backend }: &StableService) -> Result<(), KubernetesError> {
        let Origin::Adopted(adoption) = origin else { return Ok(()) };
        let service = self.adopted(name, adoption).await?.ok_or_else(|| replaced(name))?;
        let version = match backend {
            Backend::External { sockets, .. } if sockets.is_empty() => return Ok(()),
            Backend::External { .. } => return ports(&service).exactly_one().map(drop).map_err(|_| KubernetesError::Ports { service: name.to_owned() }),
            Backend::Service { name: version, .. } => version,
        };
        let (selector, _) = self.target(name, backend).await?;
        let pods = self.objects::<Pod>().list(&ListParams::default().labels_from(&selector.into_iter().collect())).await?;
        let containers = pods.iter().filter_map(|pod| pod.spec.as_ref()).flat_map(|spec| &spec.containers);
        let declared = containers.flat_map(|container| container.ports.iter().flatten()).collect::<Vec<_>>();
        let is_declared = |port: &ServicePort| {
            declared.iter().any(|declared| match &port.target_port {
                Some(IntOrString::String(target)) => declared.name.as_ref() == Some(target),
                Some(IntOrString::Int(target)) => declared.container_port == *target,
                None => declared.container_port == port.port,
            })
        };
        let unanswered = ports(&service).find(|port| !is_declared(port));
        unanswered.map_or(Ok(()), |port| Err(KubernetesError::Unanswered { service: name.to_owned(), version: version.clone(), port: port.port }))
    }

    async fn adopted(&self, name: &str, adoption: &Adoption) -> Result<Option<Service>, KubernetesError> {
        Ok(self.objects::<Service>().get_opt(name).await?.filter(|service| service.metadata.uid.as_ref() == Some(&adoption.uid)))
    }

    async fn give_back(&self, name: &str, adoption: &Adoption, deadline: Instant) -> Result<(), KubernetesError> {
        let manager = Some(self.owner.field_manager());
        let current = self.adopted(name, adoption).await?.filter(|service| service.managed_fields().iter().any(|entry| entry.manager == manager));
        let Some(current) = current else { return Ok(()) };
        let ObjectMeta { managed_fields, resource_version, .. } = self.select(&current, adoption.selector.clone(), adoption).await?.metadata;
        let others = managed_fields.into_iter().flatten().filter(|entry| entry.manager != manager).collect();
        let metadata = ObjectMeta { managed_fields: Some(others), resource_version, ..ObjectMeta::default() };
        self.objects::<Service>().patch(name, &PatchParams::default(), &Patch::Merge(Service { metadata, spec: None, status: None })).await?;
        match self.answering(name, deadline).await {
            Err(KubernetesError::Pending { .. }) => Ok(()),
            answered => answered,
        }
    }

    async fn select(&self, current: &Service, selector: BTreeMap<String, String>, adoption: &Adoption) -> Result<Service, KubernetesError> {
        let force = current.spec.as_ref().and_then(|spec| spec.selector.as_ref()) == Some(&adoption.selector);
        let name = current.name_any();
        let metadata = ObjectMeta { name: Some(name.clone()), resource_version: current.resource_version(), ..ObjectMeta::default() };
        let patch = Service { metadata, spec: Some(ServiceSpec { selector: Some(selector), ..ServiceSpec::default() }), status: None };
        let params = PatchParams { force, ..PatchParams::apply(&self.owner.field_manager()).validation_strict() };
        self.objects::<Service>().patch(&name, &params, &Patch::Apply(patch)).await.map_err(|failure| KubernetesError::conflicting(ObjectName::of::<Service>(name), failure))
    }
}

fn replaced(service: &str) -> KubernetesError { KubernetesError::Replaced { object: ObjectName::of::<Service>(service) } }

// --- [ENDPOINTS]

pub(crate) const SERVICE: &str = "kubernetes.io/service-name";
const MANAGER: &str = "endpointslice.kubernetes.io/managed-by";

impl Namespace {
    pub(crate) async fn answering(&self, service: &str, deadline: Instant) -> Result<(), KubernetesError> {
        let pods = watcher::Config::default().labels(&format!("{SERVICE}={service},{MANAGER}!={}", self.owner.manager()));
        let slices = watcher(self.objects::<EndpointSlice>(), pods);
        until(ObjectName::of::<Service>(service), deadline, slices.default_backoff().applied_objects(), |slice| {
            let is_ready = slice.endpoints.iter().flatten().any(|endpoint| endpoint.conditions.as_ref().and_then(|conditions| conditions.ready) != Some(false));
            if is_ready { ControlFlow::Break(Ok(())) } else { ControlFlow::Continue("none of its pods is ready".to_owned()) }
        })
        .await
    }

    pub async fn propose_external(&self, service: &str, port: NonZero<u16>) -> Result<Vec<Finding>, KubernetesError> {
        const EXAMPLE: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
        let socket = SocketAddr::from((EXAMPLE, port.get()));
        let backend = Backend::External { sockets: BTreeSet::from([socket]), protocol: Protocol::Http1 };
        let (selection, name) = (ListParams::default().labels(&format!("{SERVICE}={service}")), slice(service, &socket));
        let attaching = self.slices(service, None, &backend).into_iter().map(|slice| self.rehearse(slice).boxed());
        let lifecycle = [self.rehearse_watch::<EndpointSlice>(&selection).boxed(), self.rehearse_end::<EndpointSlice>(&name).boxed()];
        join_all(lifecycle.into_iter().chain(attaching)).await.into_iter().flatten().map(Finding::of).collect()
    }

    async fn attach(&self, service: &str, port: Option<&str>, backend: &Backend) -> Result<(), KubernetesError> {
        for slice in self.slices(service, port, backend) {
            self.apply(slice).await?;
        }
        Ok(())
    }

    fn slices(&self, service: &str, port: Option<&str>, backend: &Backend) -> Vec<EndpointSlice> {
        let slices = backend.sockets().into_group_map_by(|socket| slice(service, socket)).into_iter().filter_map(|(name, sockets)| {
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

    pub(crate) async fn detach(&self, service: &str, backend: &Backend, deadline: Instant) -> Result<(), KubernetesError> {
        match backend {
            Backend::Service { .. } => self.answering(service, deadline).await?,
            Backend::External { .. } => (),
        }
        let attached = backend.sockets().map(|socket| slice(service, socket)).collect::<BTreeSet<_>>();
        let slices = self.list::<EndpointSlice>(&format!("{SERVICE}={service},{MANAGER}={}", self.owner.manager())).await?;
        for slice in slices.iter().filter(|slice| !attached.contains(&slice.name_any())) {
            self.delete::<EndpointSlice>(&slice.name_any(), &slice.uid().unwrap_or_default()).await?;
        }
        Ok(())
    }
}

fn slice(service: &str, socket: &SocketAddr) -> String { format!("{service}-{}-{}", if socket.is_ipv6() { "ipv6" } else { "ipv4" }, socket.port()) }

pub(crate) fn sockets(slice: &EndpointSlice) -> impl Iterator<Item = SocketAddr> {
    let ports = slice.ports.iter().flatten().filter_map(|port| u16::try_from(port.port?).ok());
    let addresses = slice.endpoints.iter().flatten().flat_map(|endpoint| &endpoint.addresses).filter_map(|address| address.parse::<IpAddr>().ok());
    addresses.cartesian_product(ports).map(SocketAddr::from)
}
