use core::net::{IpAddr, Ipv4Addr};
use core::{mem, num::NonZero};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::Ipv4Net;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEBTreeSet;
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::network::{Mesh, Wireguard};
use zirbana::reference::{Address, Id, Kind, Rewriter, Segment};
use zirbana_mesh_networks::Membership;
use zirbana_provisioning::record::{Record, Request};
use zirbana_reachability::networks::Host;

use super::steps::StepKind;
use super::{Infrastructure, stored};
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MEMBERSHIPS]

#[stored]
pub enum MembershipRequest {
    Account(Mesh),
    Wireguard { range: Ipv4Net, address: Ipv4Addr },
}

#[stored]
pub struct JoinedMesh {
    pub request: Uuid,
    pub membership: Membership,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct MeshEnrollment<'state> {
    pub(crate) id: Uuid,
    pub(crate) mesh: Uuid,
    pub(crate) request: &'state MembershipRequest,
    pub(crate) membership: Option<&'state Membership>,
}

#[stored(stage)]
pub enum MembershipStage {
    Joining { request: Uuid, membership: Option<Membership> },
    Leaving { request: Uuid, membership: Option<Membership> },
}

// --- [NETWORKS]

#[stored]
pub enum MeshConfiguration {
    Account(Mesh),
    Wireguard(WireguardNetwork),
}

#[stored]
pub struct WireguardNetwork {
    pub range: Ipv4Net,
    pub port: NonZero<u16>,
    pub mtu: NonZero<u16>,
    pub relay: Option<Id<{ Kind::Machine }>> = None,
    pub members: BTreeMap<Id<{ Kind::Machine }>, Ipv4Addr> = BTreeMap::new(),
}

#[stored]
pub enum ConnectedMesh {
    Rules(BTreeMap<Id<{ Kind::Machine }>, MeshOpening>),
    Peers(BTreeMap<Id<{ Kind::Machine }>, MeshHost>),
}

#[stored(Default)]
pub struct MeshOpening {
    pub ports: BTreeSet<NonZero<u16>> = BTreeSet::new(),
    pub consumers: BTreeSet<IpAddr> = BTreeSet::new(),
}

#[stored]
pub struct MeshHost {
    pub host: Host<Address>,
    pub public: BTreeSet<IpAddr> = BTreeSet::new(),
}

zirbana::Rewrite! { Infrastructure: Membership }

#[derive(Debug, Clone, Copy)]
pub(crate) struct RecordedMesh<'state> {
    pub id: Uuid,
    pub state: &'state Snapshot,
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
    fn membership_records(&self) -> impl Iterator<Item = (&Name, Uuid, &Record<Infrastructure>)> {
        self.records.iter().filter_map(|(address, record)| if let [Segment::Machine(machine), Segment::Mesh(mesh)] = address.segments() { Some((machine, *mesh, record)) } else { None })
    }

    pub(crate) fn joined_meshes(&self) -> impl Iterator<Item = (&Name, Uuid, &MembershipRequest, &JoinedMesh)> {
        self.membership_records().filter_map(|(machine, mesh, record)| Some((machine, mesh, record.work_of::<MembershipRequest>()?, record.outputs_of::<MembershipRequest>()?)))
    }

    pub(crate) fn membership_requests(&self) -> impl Iterator<Item = (&Name, Uuid, &MembershipRequest)> {
        self.membership_records().flat_map(|(machine, mesh, record)| Record::live(record).filter_map(move |request| Some((machine, mesh, request.work_of::<MembershipRequest>()?))))
    }

    pub(crate) fn enrollments(&self, machine: &Name) -> impl Iterator<Item = MeshEnrollment<'_>> {
        let joined = self.joined_meshes().filter(move |(member, ..)| *member == machine);
        let joined = joined.map(|(_, mesh, request, joined)| MeshEnrollment { id: joined.request, mesh, request, membership: Some(&joined.membership) });
        let changing = self.membership_records().filter(move |(member, ..)| *member == machine).filter_map(|(_, mesh, record)| {
            let open = record.open()?;
            let (MembershipStage::Joining { request: id, membership } | MembershipStage::Leaving { request: id, membership }) = open.receipt_of::<MembershipRequest>()?;
            Some(MeshEnrollment { id: *id, mesh, request: open.work_of::<MembershipRequest>()?, membership: membership.as_ref() })
        });
        joined.chain(changing).unique_by(|enrollment| enrollment.id)
    }

    pub(crate) fn displaced(&self, machine: &Name, mesh: Uuid, request: &MembershipRequest, id: Uuid) -> impl Iterator<Item = MeshEnrollment<'_>> {
        let client = mem::discriminant(&*request.mesh());
        self.enrollments(machine).filter(move |former| if former.mesh == mesh { former.id != id } else { mem::discriminant(&*former.request.mesh()) == client })
    }

    pub(crate) fn memberships(&self) -> impl Iterator<Item = (&Name, Uuid, &JoinedMesh)> { self.joined_meshes().map(|(machine, mesh, _, joined)| (machine, mesh, joined)) }

    pub(crate) const fn mesh(&self, id: Uuid) -> RecordedMesh<'_> { RecordedMesh { id, state: self } }

    pub(crate) fn mesh_address(&self, machine: &Name) -> Option<IpAddr> {
        let latest = self.joined_meshes().filter(|(member, ..)| *member == machine).max_by_key(|&(_, mesh, ..)| self.mesh(mesh).connected_at());
        latest.and_then(|(.., request, joined)| request.addresses(&joined.membership).pop_first())
    }

    pub(crate) fn is_former_address(&self, machine: &Name, host: &str) -> bool {
        let is_own = |address: &IpAddr| self.joined_meshes().any(|(member, _, _, joined)| member == machine && joined.membership.addresses.contains(address));
        host.parse().ok().filter(is_own).is_some_and(|address| self.mesh_address(machine) != Some(address))
    }
}

impl<'state> RecordedMesh<'state> {
    // --- [MEMBERS]

    pub(crate) fn requests(self) -> impl Iterator<Item = (&'state Name, &'state MembershipRequest)> {
        self.state.membership_requests().filter(move |(_, mesh, _)| *mesh == self.id).map(|(machine, _, request)| (machine, request))
    }

    pub(crate) fn members(self) -> impl Iterator<Item = (&'state Name, &'state JoinedMesh)> {
        self.state.memberships().filter(move |(_, mesh, _)| *mesh == self.id).map(|(machine, _, joined)| (machine, joined))
    }

    pub(crate) fn present(self) -> impl Iterator<Item = (&'state Name, &'state JoinedMesh)> { self.members().filter(move |(machine, _)| !self.state.is_down(machine)) }

    pub(crate) fn member(self, machine: &Name) -> Option<&'state JoinedMesh> { self.state.outputs::<MembershipRequest>(&StepKind::Membership(machine, &self.id).into()) }

    pub(crate) fn is_member(self, machine: &Name) -> bool {
        let record = self.state.record(&StepKind::Membership(machine, &self.id).into());
        record.is_some_and(|record| record.outputs_of::<MembershipRequest>().is_some() && !matches!(record.stage::<MembershipStage>(), Some(MembershipStage::Leaving { .. })))
    }

    pub(crate) fn assigned_addresses(self) -> BTreeMap<String, NEBTreeSet<Ipv4Addr>> {
        let requested = self.requests().filter_map(|(machine, request)| if let MembershipRequest::Wireguard { address, .. } = request { Some((machine, IpAddr::V4(*address))) } else { None });
        let joined = self.members().flat_map(|(machine, joined)| joined.membership.addresses.iter().map(move |address| (machine, *address)));
        let numbered = requested.chain(joined).filter_map(|(machine, address)| if let IpAddr::V4(address) = address { Some((machine.to_string(), Some(address))) } else { None });
        grouped::<_, _, BTreeSet<_>>(numbered).into_iter().filter_map(|(machine, addresses)| Some((machine, NEBTreeSet::try_from_set(addresses)?))).collect()
    }

    // --- [NETWORK]

    fn current(self) -> Option<&'state Request<Infrastructure>> { self.state.record(&Segment::Mesh(self.id).into())?.current.as_ref() }

    fn connected_at(self) -> Option<Timestamp> { Some(self.current()?.at) }

    pub(crate) fn connected(self) -> Option<(&'state MeshConfiguration, &'state ConnectedMesh)> {
        let current = self.current()?;
        Some((current.work_of::<MeshConfiguration>()?, current.outputs_of::<MeshConfiguration>()?))
    }

    pub(crate) fn openings(self) -> Option<&'state BTreeMap<Id<{ Kind::Machine }>, MeshOpening>> { if let (_, ConnectedMesh::Rules(openings)) = self.connected()? { Some(openings) } else { None } }
}
