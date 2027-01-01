use core::mem;
use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::network::Mesh;
use zirbana::reference::{Address, Id, Kind, Rewriter, Segment};
use zirbana_mesh_networks::Membership;
use zirbana_provisioning::procedure::{Cause, Stage, Undo};
use zirbana_provisioning::record::{Record, Request};
use zirbana_reachability::networks::Host;

use super::steps::StepKind;
use super::{Infrastructure, stored};
use crate::DeploymentError;
use crate::state::Snapshot;
use crate::state::availability::Availability;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MEMBERSHIPS]

#[stored]
pub struct MembershipRequest {
    pub mesh: Mesh,
    pub address: Option<Ipv4Addr> = None,
}

impl MembershipRequest {
    pub(crate) fn addresses(&self, membership: &Membership) -> BTreeSet<IpAddr> {
        membership.addresses.iter().copied().filter(|held| self.address.is_none_or(|address| *held == IpAddr::V4(address))).collect()
    }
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

impl Stage<Infrastructure> for MembershipStage {
    fn undo(self, request: &Request<Infrastructure>, cause: Cause<'_, DeploymentError>) -> Undo<Self> {
        match (cause, self) {
            (Cause::Failed(_), _) => Undo::Irreversible,
            (Cause::Withdrawn(_), _) if request.basis.is_some() => Undo::Nothing,
            (Cause::Withdrawn(_), Self::Joining { request, membership } | Self::Leaving { request, membership }) => Undo::Stage(Self::Leaving { request, membership }),
        }
    }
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

#[derive(Debug, Clone, Copy)]
pub(crate) struct RecordedMesh<'state> {
    pub id: Uuid,
    pub state: &'state Snapshot,
}

impl<'state> RecordedMesh<'state> {
    pub(crate) fn requests(self) -> impl Iterator<Item = (&'state Name, &'state MembershipRequest)> {
        self.state.membership_requests().filter(move |(_, mesh, _)| *mesh == self.id).map(|(machine, _, request)| (machine, request))
    }

    pub(crate) fn members(self) -> impl Iterator<Item = (&'state Name, &'state JoinedMesh)> {
        self.state.joined_meshes().filter(move |(_, mesh, ..)| *mesh == self.id).map(|(machine, .., joined)| (machine, joined))
    }

    pub(crate) fn present(self) -> impl Iterator<Item = (&'state Name, &'state JoinedMesh)> { self.members().filter(move |(machine, _)| !self.state.target(*machine).is_down()) }

    pub(crate) fn behind(self, range: IpNet) -> impl Iterator<Item = (&'state Name, &'state JoinedMesh)> {
        let is_off = move |machine: &Name| matches!(self.state.target(machine).availability, Availability::Off { .. });
        self.members().filter(move |(machine, joined)| is_off(machine) && !joined.membership.ranges.contains(&range))
    }

    pub(crate) fn member(self, machine: &Name) -> Option<&'state JoinedMesh> { self.state.outputs::<MembershipRequest>(&StepKind::Membership(machine, &self.id).into()) }

    pub(crate) fn is_member(self, machine: &Name) -> bool {
        let record = self.state.record(&StepKind::Membership(machine, &self.id).into());
        record.is_some_and(|record| record.outputs_of::<MembershipRequest>().is_some() && !matches!(record.stage::<MembershipStage>(), Some(MembershipStage::Leaving { .. })))
    }

    pub(crate) fn assigned_addresses(self) -> BTreeMap<Ipv4Addr, String> {
        let requested = self.requests().filter_map(|(machine, request)| Some((machine, IpAddr::V4(request.address?))));
        let joined = self.members().flat_map(|(machine, joined)| joined.membership.addresses.iter().map(move |address| (machine, *address)));
        requested.chain(joined).filter_map(|(machine, address)| if let IpAddr::V4(address) = address { Some((address, machine.to_string())) } else { None }).collect()
    }

    pub(crate) fn connected(self) -> Option<(&'state MeshConfiguration, &'state BTreeMap<Id<{ Kind::Machine }>, Host<Address>>)> {
        let current = self.current()?;
        Some((current.work_of::<MeshConfiguration>()?, current.outputs_of::<MeshConfiguration>()?))
    }

    fn current(self) -> Option<&'state Request<Infrastructure>> { self.state.current(&Segment::Mesh(self.id).into()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

zirbana::Rewrite! { Infrastructure: Membership }

impl zirbana::reference::Rewrite<Infrastructure> for Host<Address> {
    fn rewritten(self, rewriter: &mut impl Rewriter) -> Self { self.identified(|host| rewriter.address(host)) }
}

impl Snapshot {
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
        let client = mem::discriminant(&request.mesh);
        self.enrollments(machine).filter(move |former| if former.mesh == mesh { former.id != id } else { mem::discriminant(&former.request.mesh) == client })
    }

    pub(crate) const fn mesh(&self, id: Uuid) -> RecordedMesh<'_> { RecordedMesh { id, state: self } }

    pub(crate) fn mesh_address(&self, machine: &Name) -> Option<IpAddr> {
        let latest = self.joined_meshes().filter(|(member, ..)| *member == machine).max_by_key(|&(_, mesh, ..)| self.mesh(mesh).current().map(|request| request.at));
        latest.and_then(|(.., request, joined)| request.addresses(&joined.membership).pop_first())
    }

    fn membership_records(&self) -> impl Iterator<Item = (&Name, Uuid, &Record<Infrastructure>)> {
        self.records.iter().filter_map(|(address, record)| if let [Segment::Machine(machine), Segment::Mesh(mesh)] = address.segments() { Some((machine, *mesh, record)) } else { None })
    }
}
