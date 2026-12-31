use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::join_all;
use tokio::net::lookup_host;
use zirbana::machine::{Machine, Reach};
use zirbana::names::Name;
use zirbana::network::Wireguard;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_compute::machines::AddressScope;
use zirbana_mesh_networks::Mesh;
use zirbana_ssh::Client;
use zirbana_state::StateFailure;

use super::connections::scope;
use crate::DeploymentError;
use crate::network::meshes::{Peers, leave};
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::work::meshes::{ConnectedMesh, MembershipRequest, MeshConfiguration, MeshEnrollment, RecordedMesh, WireguardNetwork};
use crate::state::work::steps::StepKind;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(crate) async fn reach<'member>(&self, members: impl IntoIterator<Item = &'member Id<{ Kind::Machine }>>, state: &Snapshot) -> BTreeMap<Id<{ Kind::Machine }>, zirbana_machine::Machine> {
        let opening = members.into_iter().filter(|member| !state.is_down(member.name())).filter_map(|member| self.declared_machine(member, state)).map(async |machine| {
            let opened = self.client(machine, state).await;
            let opened = opened.inspect_err(|error| tracing::warn!(machine = %machine.id, error = %Report::new(error), "does not answer, so its peers go on without it"));
            Some((machine.id.clone(), opened.ok()?.into()))
        });
        join_all(opening).await.into_iter().flatten().collect()
    }

    // --- [DEPARTURES]

    async fn mesh_without(&self, machine: &Name, mesh: RecordedMesh<'_>, request: &MembershipRequest, goes: impl Fn(&Name) -> bool) -> Result<Mesh, DeploymentError> {
        match request {
            MembershipRequest::Account(account) => Ok(self.accounts.mesh(account).await?),
            MembershipRequest::Wireguard { range, .. } => {
                let Wireguard { port, mtu, .. } = Wireguard { .. };
                let unconnected = || mesh.peers(WireguardNetwork { range: *range, port, mtu, .. }, BTreeMap::new());
                let staying = mesh.wireguard().unwrap_or_else(unconnected).among(|member| member.name() != machine && mesh.is_member(member.name()));
                let machines = self.reach(staying.declared.members.keys().filter(|member| !goes(member.name())), mesh.state).await;
                Ok(Peers { machines, ..staying }.network()?.into())
            }
        }
    }

    async fn withdraw_member(
        &self,
        state: &Snapshot,
        (machine, client): (&Name, Option<&Client>),
        MeshEnrollment { id, mesh, request, membership }: MeshEnrollment<'_>,
        goes: impl Fn(&Name) -> bool,
    ) -> Result<(), DeploymentError> {
        let mesh = state.mesh(mesh);
        let network = self.mesh_without(machine, mesh, request, &goes).await?;
        let needs_word = |member: &str| !state.membership_requests().any(|(name, ..)| name.as_ref() == member && (state.is_down(name) || goes(name)));
        let own = state.enrollments(machine).map(|enrollment| enrollment.id).collect::<BTreeSet<_>>();
        let users = leave(&network, id, membership, client, needs_word).await?;
        let connected = mesh.connected().filter(|_| !users.is_subset(&own));
        if let Some((MeshConfiguration::Account(declared), ConnectedMesh::Rules(openings))) = connected {
            let account = self.accounts.mesh(declared).await?;
            let staying = openings.iter().filter(|(member, _)| member.name() != machine).map(|(member, opening)| (member.clone(), opening.clone())).collect();
            mesh.admit(&account, declared, &staying).await?;
        }
        Ok(())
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

impl Claimed<'_> {
    pub(crate) async fn leave_meshes(&self, machine: &Name, client: Option<&Client>, goes: impl Fn(&Name) -> bool) -> Result<(), DeploymentError> {
        let (state, own) = (self.state(), Address::from(StepKind::Machine(machine)));
        if state.enrollments(machine).next().is_none() {
            return Ok(());
        }
        let meshes = state.enrollments(machine).map(|enrollment| Address::from(Segment::Mesh(enrollment.mesh)));
        let leaving = async |beside: &Claimed<'_>| {
            let writer = if beside.claim.writes(&own) { beside } else { self };
            writer.end_memberships(machine, client, goes).await
        };
        self.briefly(meshes.chain([own.clone()]), format_args!("end the memberships of {own}"), leaving).await
    }

    pub(crate) async fn end_membership(&self, member: (&Name, Option<&Client>), enrollment: MeshEnrollment<'_>, goes: impl Fn(&Name) -> bool) -> Result<(), DeploymentError> {
        let _turn = self.shared.meshes.lock().await;
        self.withdraw_member(&*self.claim.current().await?, member, enrollment, goes).await
    }

    async fn end_memberships(&self, machine: &Name, client: Option<&Client>, goes: impl Fn(&Name) -> bool) -> Result<(), DeploymentError> {
        let _turn = self.shared.meshes.lock().await;
        let state = self.claim.current().await?;
        let ending = state.enrollments(machine).map(async |enrollment| self.withdraw_member(&state, (machine, client), enrollment, &goes).await.map_err(|error| (enrollment.mesh, error)));
        let (left_open, failures): (BTreeSet<_>, Vec<_>) = join_all(ending).await.into_iter().filter_map(Result::err).unzip();
        let forgetting = self.claim.update(|draft| {
            draft.forget_memberships(machine, |mesh| !left_open.contains(&mesh));
            Ok::<_, StateFailure>(())
        });
        forgetting.await?;
        DeploymentError::all(failures)
    }

    pub(crate) async fn shut_out(&self, machine: &Machine) -> Result<bool, DeploymentError> {
        let (name, state) = (machine.id.name(), self.state());
        let is_out = state.enrollments(name).next().is_none();
        let may_leave = is_out || self.answers_outside_meshes(machine, &state).await;
        if may_leave && !is_out {
            self.leave_meshes(name, None, |member| state.is_departing(member)).await?;
        }
        Ok(may_leave)
    }
}
