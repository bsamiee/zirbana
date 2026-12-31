use core::fmt::Debug;
use core::net::{IpAddr, SocketAddr};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io::ErrorKind;
use std::path::Path;

use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use k8s_openapi::ClusterResourceScope;
use k8s_openapi::api::coordination::v1::Lease;
use k8s_openapi::api::core::v1::{Node, NodeSystemInfo};
use k8s_openapi::api::storage::v1::VolumeAttachment;
use kube::api::ListParams;
use kube::{Api, Resource, ResourceExt};
use nonempty_collections::NEVec;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, de};
use tokio::time::timeout;
use zirbana_kubernetes::nodes::{self, Occupant, Readiness};
use zirbana_kubernetes::{Cluster, KubernetesError};
use zirbana_machine::Machine;

use crate::configuration::NodeName;
use crate::connection::{address, connect};
use crate::errors::K3sError;
use crate::etcd;
use crate::members::Host;
use crate::release::{InvalidVersion, Version};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const CORDON: &str = concat!(env!("CARGO_PKG_NAME"), "/cordon");

// --- [TYPES] ---------------------------------------------------------------------------

// --- [HOSTS]

#[derive(Debug, Clone)]
pub enum Installation {
    Unknown,
    None(Box<NodeSystemInfo>),
    K3s(Box<Host>),
}

// --- [ETCD]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EtcdMember {
    #[serde(default)]
    pub name: String,
    #[serde(rename = "peerURLs", deserialize_with = "peer_address")]
    pub address: IpAddr,
    #[serde(default)]
    pub is_learner: bool,
}

impl EtcdMember {
    pub fn node(&self) -> NodeName { NodeName::of_member(&self.name).unwrap_or_else(|| self.address.to_string().as_str().into()) }
}

fn peer_address<'de, D: Deserializer<'de>>(deserializer: D) -> Result<IpAddr, D::Error> {
    let peers = Vec::<String>::deserialize(deserializer)?;
    let peer = peers.iter().find_map(|peer| peer.strip_prefix("https://")?.parse::<SocketAddr>().ok());
    peer.map(|peer| peer.ip()).ok_or_else(|| de::Error::custom("a member of etcd states no IP address for its peers"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seat {
    Learner(EtcdMember),
    Voter { member: EtcdMember, is_ready: bool },
    OtherCluster,
}

// --- [KUBERNETES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::Display, strum::EnumString)]
#[strum(serialize_all = "lowercase")]
pub enum Cordon {
    Convergence,
    Maintenance,
}

impl Cordon {
    pub(crate) fn of(node: &Node) -> Option<Self> { node.annotations().get(CORDON)?.parse().ok() }
}

#[derive(Debug, Clone)]
pub struct Registration {
    pub node: nodes::Node,
    pub cordon: Option<Cordon>,
    pub occupants: Option<Vec<Occupant>>,
    pub volumes: BTreeSet<String>,
}

impl Registration {
    pub(crate) fn is_ready(&self) -> bool { self.node.readiness == Readiness::Ready }

    pub(crate) fn is_vacant(&self) -> bool { self.occupants.as_ref().is_some_and(Vec::is_empty) }

    pub(crate) fn is_drained(&self) -> bool { !self.node.is_schedulable && self.is_vacant() }

    pub(crate) fn is_withdrawn(&self) -> bool { self.node.is_out_of_service || self.cordon == Some(Cordon::Convergence) }

    pub(crate) fn release(&self) -> Result<Option<Version>, InvalidVersion> { Some(&self.node.system.kubelet_version).filter(|version| !version.is_empty()).map(|version| version.parse()).transpose() }
}

// --- [NODES]

#[derive(Debug, Clone)]
pub struct Status {
    pub installation: Installation = Installation::Unknown,
    pub seat: Option<Seat> = None,
    pub registration: Option<Registration> = None,
}

impl Status {
    pub fn host(&self) -> Option<&Host> {
        match &self.installation {
            Installation::K3s(host) => Some(host),
            Installation::Unknown | Installation::None(_) => None,
        }
    }

    pub const fn votes(&self) -> bool { matches!(self.seat, Some(Seat::Voter { is_ready: true, .. })) }
}

#[derive(Debug, Clone)]
pub struct Observation {
    pub nodes: BTreeMap<NodeName, Status>,
    pub control_plane: Result<BTreeMap<String, Timestamp>, Option<String>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Observation {
    pub(crate) async fn read(machines: &BTreeMap<NodeName, Machine>, within: Duration) -> Result<Self, K3sError> {
        let hosts = machines.iter().map(async |(node, machine)| match timeout(within, Installation::read(machine)).await {
            Ok(Ok(installation)) => Ok((node.clone(), Status { installation, .. })),
            Ok(Err(failure)) if !failure.is_silence() => Err(failure),
            Ok(Err(_)) | Err(_) => Ok((node.clone(), Status { .. })),
        });
        let nodes = join_all(hosts).await.into_iter().collect::<Result<BTreeMap<_, _>, _>>()?;
        let failure = match timeout(within, Self::join(&nodes, machines)).await {
            Ok(Ok(Some(observation))) => return Ok(observation),
            Ok(Err(failure)) if matches!(failure.kind(), ErrorKind::PermissionDenied | ErrorKind::InvalidInput) => return Err(failure),
            Ok(Ok(None)) => None,
            Ok(Err(failure)) => Some(Report::new(failure).to_string()),
            Err(elapsed) => Some(elapsed.to_string()),
        };
        Ok(Self { nodes, control_plane: Err(failure) })
    }

    async fn join(hosts: &BTreeMap<NodeName, Status>, machines: &BTreeMap<NodeName, Machine>) -> Result<Option<Self>, K3sError> {
        let holders = hosts.iter().filter_map(|(node, status)| Some((node, status.host()?.database.as_ref()?.member.as_deref()?, machines.get(node)?))).collect::<Vec<_>>();
        let Some(servers) = NEVec::try_from_vec(holders.iter().map(|(.., server)| (*server).clone()).collect()) else { return Ok(None) };
        let cluster = connect(servers).await?;
        let loopback = address(cluster.server()).ok_or(K3sError::NoServer)?.ip();
        let probes = holders.iter().map(async |(node, _, server)| match server.current().await {
            Ok(server) => ((*node).clone(), etcd::is_ready(&server, loopback).await),
            Err(_) => ((*node).clone(), false),
        });
        let (members, registered, volumes, renewals, probes) = tokio::join!(etcd::members(&cluster), list::<Node>(&cluster), attached(&cluster), renewals(&cluster), join_all(probes));
        let (members, registered, mut volumes, renewals) = (members?, registered?, volumes?, renewals?);
        let answering = probes.into_iter().filter(|(_, is_ready)| *is_ready).map(|(node, _)| node).collect::<BTreeSet<_>>();
        let is_voter = |node: &&Node| node.status.iter().flat_map(|status| status.conditions.iter().flatten()).any(|condition| condition.type_ == "EtcdIsVoter" && condition.status == "True");
        let voters = registered.iter().filter(is_voter).map(|node| NodeName::from(node.name_any().as_str())).collect::<BTreeSet<_>>();
        let registered = registered.into_iter().map(|node| (volumes.remove(&node.name_any()).unwrap_or_default(), node)).collect::<Vec<_>>();
        let registrations = join_all(registered.into_iter().map(async |(volumes, node)| Registration::read(&cluster, node, volumes).await)).await;
        let mut registrations = registrations.into_iter().collect::<Result<BTreeMap<_, _>, _>>()?;

        let is_foreign = |(node, name, _): &&(&NodeName, &str, &Machine)| answering.contains(*node) && !members.iter().any(|member| member.name == *name);
        let foreign = holders.iter().filter(is_foreign).map(|(node, ..)| ((*node).clone(), Seat::OtherCluster)).collect::<Vec<_>>();
        let seat = |member: EtcdMember| {
            let node = member.node();
            let is_unread = hosts.get(&node).is_none_or(|status| matches!(status.installation, Installation::Unknown));
            let is_ready = answering.contains(&node) || is_unread && voters.contains(&node) && registrations.get(&node).is_some_and(Registration::is_ready);
            (node, if member.is_learner || member.name.is_empty() { Seat::Learner(member) } else { Seat::Voter { member, is_ready } })
        };
        let mut seats = members.into_iter().map(seat).chain(foreign).collect::<BTreeMap<_, _>>();
        let names = hosts.keys().chain(seats.keys()).chain(registrations.keys()).cloned().collect::<BTreeSet<_>>();
        let nodes = names.into_iter().map(|name| {
            let installation = hosts.get(&name).map_or(Installation::Unknown, |status| status.installation.clone());
            let status = Status { installation, seat: seats.remove(&name), registration: registrations.remove(&name) };
            (name, status)
        });
        Ok(Some(Self { nodes: nodes.collect(), control_plane: Ok(renewals) }))
    }
}

impl Installation {
    async fn read(machine: &Machine) -> Result<Self, K3sError> {
        const SYSTEM: [&str; 3] = ["/etc/machine-id", "/proc/sys/kernel/random/boot_id", "/sys/class/dmi/id/product_uuid"];
        let machine = machine.current().await?.root();
        if let Some(host) = Host::observe(&machine).await? {
            return Ok(Self::K3s(host.into()));
        }
        let files = machine.contents::<Vec<u8>>(SYSTEM).await?;
        let [machine_id, boot_id, system_uuid] = SYSTEM.map(|path| files.get(Path::new(path)).map_or_default(|id| String::from_utf8_lossy(id.trim_ascii()).into_owned()));
        Ok(Self::None(NodeSystemInfo { machine_id, boot_id, system_uuid, ..NodeSystemInfo::default() }.into()))
    }
}

impl Registration {
    async fn read(cluster: &Cluster, node: Node, volumes: BTreeSet<String>) -> Result<(NodeName, Self), K3sError> {
        let (cordon, node) = (Cordon::of(&node), nodes::Node::from(node));
        let occupants = match node.readiness {
            Readiness::Ready if node.is_schedulable && !node.is_out_of_service => None,
            Readiness::Ready | Readiness::NotReady { .. } | Readiness::Silent { .. } => Some(cluster.occupants(&node.name).await?),
        };
        Ok((NodeName::from(node.name.as_str()), Self { node, cordon, occupants, volumes }))
    }
}

async fn attached(cluster: &Cluster) -> Result<BTreeMap<String, BTreeSet<String>>, KubernetesError> {
    let volumes = list::<VolumeAttachment>(cluster).await?.into_iter().map(|attachment| {
        let name = attachment.name_any();
        (attachment.spec.node_name, attachment.spec.source.persistent_volume_name.unwrap_or(name))
    });
    Ok(volumes.into_grouping_map().collect::<BTreeSet<_>>().into_iter().collect())
}

async fn renewals(cluster: &Cluster) -> Result<BTreeMap<String, Timestamp>, KubernetesError> {
    const CONTROLLERS: [&str; 2] = ["kube-controller-manager", "kube-scheduler"];
    let leases = Api::<Lease>::namespaced(cluster.api().clone(), "kube-system").list(&ListParams::default()).await?;
    let led = leases.items.into_iter().filter(|lease| CONTROLLERS.contains(&lease.name_any().as_str()));
    Ok(led.filter_map(|lease| Some((lease.name_any(), Timestamp::from_second(lease.spec?.renew_time?.0.as_second()).ok()?))).collect())
}

pub(crate) async fn list<K>(cluster: &Cluster) -> Result<Vec<K>, KubernetesError>
where K: Resource<DynamicType = (), Scope = ClusterResourceScope> + Clone + Debug + DeserializeOwned {
    Ok(Api::<K>::all(cluster.api().clone()).list(&ListParams::default()).await?.items)
}
