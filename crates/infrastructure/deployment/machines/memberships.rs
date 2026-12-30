use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{OptionFuture, join_all};
use tokio::net::lookup_host;
use tokio::sync::MutexGuard;
use uuid::Uuid;
use zirbana::machine::{Machine, Reach};
use zirbana::names::Name;
use zirbana::network::Wireguard;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_compute::machines::AddressScope;
use zirbana_mesh_networks::{Membership, Mesh};
use zirbana_ssh::Client;
use zirbana_state::{Scope, StateFailure};

use super::connections::{Connections, scope};
use crate::DeploymentError;
use crate::changes::machine_address;
use crate::network::meshes::leave;
use crate::state::work::meshes::{ConnectedMesh, MembershipRequest, MeshConfiguration, WireguardNetwork};
use crate::state::{Claim, Snapshot};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Connections<'_> {
    pub(crate) async fn reach<'member>(&self, members: impl IntoIterator<Item = &'member Id<{ Kind::Machine }>>, state: &Snapshot) -> BTreeMap<Id<{ Kind::Machine }>, zirbana_machine::Machine> {
        let opening = members.into_iter().filter(|member| !state.is_down(member.name())).filter_map(|member| self.declared(member, state)).map(async |machine| {
            let opened = self.client(machine, state).await;
            let opened = opened.inspect_err(|error| tracing::warn!(machine = %machine.id, error = %Report::new(error), "a member of the mesh does not answer"));
            Some((machine.id.clone(), opened.ok()?.into()))
        });
        join_all(opening).await.into_iter().flatten().collect()
    }

    // --- [DEPARTURES]

    async fn mesh_without(&self, machine: &Name, (id, request): (Uuid, &MembershipRequest), state: &Snapshot, goes: impl Fn(&Name) -> bool) -> Result<Mesh, DeploymentError> {
        match request {
            MembershipRequest::Account(mesh) => Ok(self.operator.supplier_accounts().await?.mesh(mesh).await?.mesh),
            MembershipRequest::Wireguard { range, .. } => {
                let Wireguard { port, mtu, .. } = Wireguard { .. };
                let recorded = state.wireguard(id).map(|(network, hosts)| (network.clone(), hosts.clone()));
                let (network, hosts) = recorded.unwrap_or_else(|| (WireguardNetwork { range: *range, port, mtu, relay: None, members: BTreeMap::new() }, BTreeMap::new()));
                let staying = network.among(|member| member.name() != machine && state.is_member(member.name(), id));
                let reached = self.reach(staying.members.keys().filter(|member| !goes(member.name())), state).await;
                Ok(staying.network((id, staying.ranges(id, state)), &hosts, state, &reached)?.into())
            }
        }
    }

    pub(crate) async fn end_membership(
        &self,
        _: &MutexGuard<'_, ()>,
        state: &Snapshot,
        (machine, client): (&Name, Option<&Client>),
        (id, request, enrollment, membership): (Uuid, &MembershipRequest, Uuid, Option<&Membership>),
        goes: impl Fn(&Name) -> bool,
    ) -> Result<(), DeploymentError> {
        let mesh = self.mesh_without(machine, (id, request), state, &goes).await?;
        let needs_word = |member: &str| !state.membership_requests().any(|(name, ..)| name.as_ref() == member && (state.is_down(name) || goes(name)));
        let own = state.enrollments(machine).map(|(_, _, enrollment, _)| enrollment).collect::<BTreeSet<_>>();
        let users = leave(&mesh, enrollment, membership, client, needs_word).await?;
        let connected = state.mesh(id).filter(|_| !users.is_subset(&own));
        if let Some((MeshConfiguration::Account(mesh), ConnectedMesh::Rules(openings))) = connected {
            let account = self.operator.supplier_accounts().await?.mesh(mesh).await?;
            let staying = openings.iter().filter(|(member, _)| member.name() != machine).map(|(member, opening)| (member.clone(), opening.clone())).collect();
            account.admit((id, state), mesh, &staying).await?;
        }
        Ok(())
    }

    pub(crate) async fn leave_meshes(&self, claim: &Claim, machine: &Name, client: Option<&Client>, goes: impl Fn(&Name) -> bool) -> Result<(), DeploymentError> {
        let own = machine_address(machine, None);
        let meshes = claim.state().enrollments(machine).map(|(mesh, ..)| Address::from(Segment::Mesh(mesh))).collect::<BTreeSet<_>>();
        if meshes.is_empty() {
            return Ok(());
        }
        let unclaimed = meshes.into_iter().chain([own.clone()]).filter(|address| !claim.writes(address)).collect::<BTreeSet<_>>();
        let opening = (!unclaimed.is_empty()).then(async || {
            let holder = self.operator.host.claimant(format_args!("end the memberships of {own}"));
            Ok::<_, DeploymentError>(self.operator.store().await?.open(&self.operator.name(), Scope::write(&unclaimed), &holder).await?)
        });
        let beside = OptionFuture::from(opening).await.transpose()?;
        let writer = beside.as_ref().filter(|beside| beside.writes(&own)).unwrap_or(claim);
        let left = self.end_memberships(writer, machine, client, goes).await;
        match beside {
            Some(beside) => beside.finish(left).await,
            None => left,
        }
    }

    async fn end_memberships(&self, claim: &Claim, machine: &Name, client: Option<&Client>, goes: impl Fn(&Name) -> bool) -> Result<(), DeploymentError> {
        let turn = self.operator.meshes.lock().await;
        let state = claim.current().await?;
        let ending = state.enrollments(machine).map(async |membership| {
            let mesh = membership.0;
            self.end_membership(&turn, &state, (machine, client), membership, &goes).await.map_err(|error| (mesh, error))
        });
        let (left_open, failures): (BTreeSet<_>, Vec<_>) = join_all(ending).await.into_iter().filter_map(Result::err).unzip();
        let forgetting = claim.update(|draft| {
            draft.forget_memberships(machine, |mesh| !left_open.contains(&mesh));
            Ok::<_, StateFailure>(())
        });
        forgetting.await?;
        DeploymentError::all(failures)
    }

    pub(crate) async fn shut_out(&self, claim: &Claim, machine: &Machine) -> Result<bool, DeploymentError> {
        let (name, state) = (machine.id.name(), claim.state());
        let is_out = state.enrollments(name).next().is_none();
        let may_leave = is_out || self.answers_outside_meshes(machine, &state).await;
        if may_leave && !is_out {
            self.leave_meshes(claim, name, None, |member| state.is_departing(member)).await?;
        }
        Ok(may_leave)
    }

    pub(crate) async fn answers_outside_meshes(&self, machine: &Machine, state: &Snapshot) -> bool {
        let own = state.memberships().filter(|(member, ..)| *member == machine.id.name()).flat_map(|(.., joined)| joined.membership.addresses.iter().copied()).collect::<BTreeSet<_>>();
        match machine.reach() {
            Reach::Direct(host, login) => lookup_host((host.to_string(), login.port.get())).await.is_ok_and(|mut found| found.any(|address| !own.contains(&address.ip().to_canonical()))),
            Reach::Created(login) | Reach::Found(login) => match scope(&login) {
                Some(AddressScope::Public) => true,
                within => self.server(machine, state.into()).await.is_ok_and(|server| server.is_some_and(|server| server.observed.address(within).is_some())),
            },
            Reach::Priced => false,
        }
    }
}
