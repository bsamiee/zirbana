use core::net::{IpAddr, Ipv4Addr};
use core::{mem, num::NonZero};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::Ipv4Net;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEBTreeSet;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::network::{Mesh, Wireguard};
use zirbana::reference::{Address, Id, Kind, Rewriter, Segment};
use zirbana_mesh_networks::Membership;
use zirbana_provisioning::record::Record;
use zirbana_reachability::networks::{Attachment, Host};

use super::{Infrastructure, Resource, Rewrite, Settled, Staged};
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MEMBERSHIPS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum MembershipRequest {
    Account(Mesh),
    Wireguard { range: Ipv4Net, address: Ipv4Addr },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JoinedMesh {
    pub request: Uuid,
    pub membership: Membership,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite, strum::IntoStaticStr)]
#[serde(rename_all = "camelCase")]
#[strum(serialize_all = "camelCase", const_into_str)]
pub enum MembershipStage {
    Joining { request: Uuid, membership: Option<Membership> },
    Leaving { request: Uuid, membership: Option<Membership> },
}

impl Staged for MembershipStage {
    fn stage(&self) -> &'static str { self.into_str() }

    fn exclusion(&self, _: &Name) -> Option<String> { None }
}

// --- [NETWORKS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase")]
pub enum MeshConfiguration {
    Account(Mesh),
    Wireguard(WireguardNetwork),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WireguardNetwork {
    pub range: Ipv4Net,
    pub port: NonZero<u16>,
    pub mtu: NonZero<u16>,
    pub relay: Option<Id<{ Kind::Machine }>>,
    pub members: BTreeMap<Id<{ Kind::Machine }>, Ipv4Addr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase")]
pub enum ConnectedMesh {
    Rules(BTreeMap<Id<{ Kind::Machine }>, MeshOpening>),
    Peers(BTreeMap<Id<{ Kind::Machine }>, MeshHost>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MeshOpening {
    pub ports: BTreeSet<NonZero<u16>>,
    pub consumers: BTreeSet<IpAddr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Rewrite)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MeshHost {
    pub host: Host<Address>,
    pub public: BTreeSet<Attachment>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl zirbana::reference::Rewrite<Infrastructure> for Host<Address> {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self { self.identified(|host| rewriter.address(host)) }
}

impl MembershipRequest {
    pub(crate) fn mesh(&self) -> Cow<'_, Mesh> {
        match self {
            Self::Account(mesh) => Cow::Borrowed(mesh),
            Self::Wireguard { range, .. } => Cow::Owned(Wireguard { range: Some(*range), .. }.into()),
        }
    }

    pub(crate) fn addresses(&self, membership: &Membership) -> BTreeSet<IpAddr> {
        let is_requested = |held: &IpAddr| if let Self::Wireguard { address, .. } = self { *held == IpAddr::V4(*address) } else { true };
        membership.addresses.iter().copied().filter(is_requested).collect()
    }
}

impl MeshOpening {
    pub(crate) fn joined(&self, other: &Self) -> Self { Self { ports: &self.ports | &other.ports, consumers: &self.consumers | &other.consumers } }
}

impl Snapshot {
    pub(crate) fn joined_meshes(&self) -> impl Iterator<Item = (&Name, Uuid, &MembershipRequest, &JoinedMesh)> {
        self.records.iter().filter_map(|(address, record)| match address.segments() {
            [Segment::Machine(machine), Segment::Mesh(mesh)] => Some((machine, *mesh, MembershipRequest::work(&record.current.as_ref()?.work)?, record.outputs_of::<MembershipRequest>()?)),
            _ => None,
        })
    }

    pub(crate) fn enrollments(&self, machine: &Name) -> impl Iterator<Item = (Uuid, &MembershipRequest, Uuid, Option<&Membership>)> {
        let joined = self.joined_meshes().filter(move |(member, ..)| *member == machine);
        let joined = joined.map(|(_, mesh, request, JoinedMesh { request: enrollment, membership })| (mesh, request, *enrollment, Some(membership)));
        let changing = self.records.iter().filter_map(move |(address, record)| match address.segments() {
            [Segment::Machine(member), Segment::Mesh(mesh)] if member == machine => {
                let open = record.open()?;
                let (MembershipStage::Joining { request, membership } | MembershipStage::Leaving { request, membership }) = MembershipRequest::receipt(open.receipt.as_ref()?)?;
                Some((*mesh, MembershipRequest::work(&open.work)?, *request, membership.as_ref()))
            }
            _ => None,
        });
        joined.chain(changing).unique_by(|(_, _, enrollment, _)| *enrollment)
    }

    pub(crate) fn displaced(&self, machine: &Name, (id, request): (Uuid, &MembershipRequest), enrollment: Uuid) -> impl Iterator<Item = (Uuid, &MembershipRequest, Uuid, Option<&Membership>)> {
        let client = mem::discriminant(&*request.mesh());
        self.enrollments(machine).filter(move |(mesh, held, former, _)| if *mesh == id { *former != enrollment } else { mem::discriminant(&*held.mesh()) == client })
    }

    pub(crate) fn memberships(&self) -> impl Iterator<Item = (&Name, Uuid, &JoinedMesh)> { self.joined_meshes().map(|(machine, mesh, _, joined)| (machine, mesh, joined)) }

    pub(crate) fn membership_requests(&self) -> impl Iterator<Item = (&Name, Uuid, &MembershipRequest)> {
        let live = self.records.iter().flat_map(|(address, record)| Record::live(record).map(move |request| (address, request)));
        live.filter_map(|(address, request)| match address.segments() {
            [Segment::Machine(machine), Segment::Mesh(mesh)] => Some((machine, *mesh, MembershipRequest::work(&request.work)?)),
            _ => None,
        })
    }

    pub(crate) fn is_member(&self, machine: &Name, mesh: Uuid) -> bool {
        let record = self.record(&Address::from(Segment::Machine(machine.clone())).child(Segment::Mesh(mesh)));
        record.is_some_and(|record| record.outputs_of::<MembershipRequest>().is_some() && !matches!(record.stage::<MembershipStage>(), Some(MembershipStage::Leaving { .. })))
    }

    pub(crate) fn mesh(&self, mesh: Uuid) -> Option<(&MeshConfiguration, &ConnectedMesh)> {
        let connected = self.record(&Segment::Mesh(mesh).into())?.current.as_ref()?;
        Some((MeshConfiguration::work(&connected.work)?, connected.outputs_of::<MeshConfiguration>()?))
    }

    pub(crate) fn assigned_addresses(&self, mesh: Uuid) -> BTreeMap<String, NEBTreeSet<Ipv4Addr>> {
        let requested = self.membership_requests().filter(|(_, of, _)| *of == mesh).filter_map(|(machine, _, request)| match request {
            MembershipRequest::Wireguard { address, .. } => Some((machine.to_string(), vec![*address])),
            MembershipRequest::Account(_) => None,
        });
        let joined = self.memberships().filter(|(_, of, _)| *of == mesh).map(|(machine, _, joined)| {
            let addresses = joined.membership.addresses.iter().filter_map(|address| if let IpAddr::V4(address) = address { Some(*address) } else { None });
            (machine.to_string(), addresses.collect())
        });
        grouped::<_, _, BTreeSet<_>>(requested.chain(joined)).into_iter().filter_map(|(machine, addresses)| Some((machine, NEBTreeSet::try_from_set(addresses)?))).collect()
    }

    pub(crate) fn connected_at(&self, mesh: Uuid) -> Option<Timestamp> { Some(self.record(&Segment::Mesh(mesh).into())?.current.as_ref()?.at) }

    pub(crate) fn mesh_address(&self, machine: &Name) -> Option<IpAddr> {
        let latest = self.joined_meshes().filter(|(member, ..)| *member == machine).max_by_key(|&(_, mesh, ..)| self.connected_at(mesh));
        latest.and_then(|(.., request, joined)| request.addresses(&joined.membership).pop_first())
    }

    pub(crate) fn is_former_address(&self, machine: &Name, host: &str) -> bool {
        let is_own = |address: &IpAddr| self.joined_meshes().any(|(member, _, _, joined)| member == machine && joined.membership.addresses.contains(address));
        host.parse().ok().filter(is_own).is_some_and(|address| self.mesh_address(machine) != Some(address))
    }
}
