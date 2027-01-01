use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_mesh_networks::Membership;
use zirbana_mesh_networks::wireguard::{KeyChange, Network};

use super::{OpenRotation, Selection, exemption, keeps};
use crate::DeploymentError;
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::work::meshes::{JoinedMesh, MembershipRequest};
use crate::state::work::steps::StepKind;

// --- [TYPES] ---------------------------------------------------------------------------

struct Audience {
    mesh: Uuid,
    members: BTreeSet<Id<{ Kind::Machine }>>,
    machines: BTreeMap<Id<{ Kind::Machine }>, zirbana_machine::Machine>,
    reachable_later: BTreeSet<Id<{ Kind::Machine }>>,
}

impl Audience {
    async fn open(operator: &Operator<'_>, mesh: Uuid, state: &Snapshot) -> Self {
        let connected = state.mesh(mesh).wireguard().into_iter().flat_map(|peers| peers.declared.members.into_keys());
        let members = connected.filter(|member| state.mesh(mesh).member(member.name()).is_some()).collect::<BTreeSet<_>>();
        let machines = operator.reach(&members, state).await;
        let down = members.iter().filter(|member| state.target(member.name()).is_down()).filter_map(|member| operator.declared_machine(member, state));
        let returning = join_all(down.map(async |machine| operator.answers_outside_meshes(machine, state).await.then(|| machine.id.clone()))).await;
        Self { mesh, members, machines, reachable_later: returning.into_iter().flatten().collect() }
    }

    fn address(&self, member: &Id<{ Kind::Machine }>) -> Address { membership(member.name(), self.mesh) }

    fn network(&self, state: &Snapshot) -> Result<Network, DeploymentError> {
        let peers = state.mesh(self.mesh).wireguard().ok_or(DeploymentError::unresolved("the WireGuard network is absent from the deployment record"))?;
        peers.among(|member| self.members.contains(member)).network(&self.machines)
    }

    // --- [REFUSALS]

    fn refusal(&self, state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> Option<String> {
        let unconnected = || (!self.members.contains(machine)).then(|| "its mesh does not connect it yet, which the next `apply` does".to_owned());
        let silent = || (!self.machines.contains_key(machine)).then(|| keeps("silent"));
        exemption(state, machine).or_else(unconnected).or_else(silent).or_else(|| self.cut_off(|member| !self.machines.contains_key(member)))
    }

    fn cut_off(&self, is_unheard: impl Fn(&Id<{ Kind::Machine }>) -> bool) -> Option<String> {
        let mut losing = self.members.iter().filter(|member| is_unheard(member) && !self.reachable_later.contains(*member)).peekable();
        losing.peek().is_some().then(|| format!("{} cannot hear of its next key now and would lose the connection to it. Rotate it again once they answer", losing.format(", ")))
    }

    // --- [KEYS]

    fn has_changed(&self, state: &Snapshot, machine: &Id<{ Kind::Machine }>, former: &Membership) -> bool {
        state.mesh(self.mesh).member(machine.name()).is_none_or(|joined| joined.membership.member != former.member)
    }

    async fn change_key(&self, claimed: &Claimed<'_>, machine: &Id<{ Kind::Machine }>, former: &Membership) -> Result<Option<String>, DeploymentError> {
        let state = claimed.state();
        if self.has_changed(&state, machine, former) {
            return Ok(None);
        }
        if let Some(reason) = self.refusal(&state, machine) {
            return Ok(Some(reason));
        }
        let network = self.network(&state)?;
        claimed.claim.admit().await?;
        let change = match network.change_key(former).await {
            Ok(change) => change,
            Err(error) => return Ok(Some(format!("its next key is not ready: {}", Report::new(error)))),
        };
        if let Some(reason) = self.cut_off(|member| change.unheard.contains_key(member.name().as_ref())) {
            return Ok(Some(reason));
        }
        let changed = change.complete().await;
        let KeyChange { membership, .. } = changed.map_err(|error| DeploymentError::from(error).during("put the next key of its mesh into use").at(machine))?;
        claimed.claim.record(&self.address(machine), |record| record.revise_outputs::<MembershipRequest>(|joined| JoinedMesh { membership, ..joined })).await?;
        Ok(None)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Selection<'_> {
    pub(super) async fn memberships(&self) -> (BTreeMap<Uuid, BTreeMap<Id<{ Kind::Machine }>, Membership>>, BTreeMap<Address, String>) {
        let joined = self.state.joined_meshes().filter(|(.., request, _)| request.address.is_some());
        let selected = joined.filter_map(|(name, mesh, _, joined)| {
            let machine = self.operator.find::<Machine>(name)?;
            self.includes(&membership(name, mesh)).then_some((mesh, (&machine.id, &joined.membership)))
        });
        let reading = selected.into_group_map().into_iter().map(async |(mesh, members)| {
            let audience = Audience::open(self.operator, mesh, self.state).await;
            let judged = members.into_iter().map(|(machine, membership)| match self.exemption(machine).or_else(|| audience.refusal(self.state, machine)) {
                Some(reason) => Err((audience.address(machine), reason)),
                None => Ok((mesh, [(machine.clone(), Membership { name: machine.name().to_string(), ..membership.clone() })])),
            });
            judged.collect::<Vec<_>>()
        });
        let (changing, kept): (Vec<_>, BTreeMap<_, _>) = join_all(reading).await.into_iter().flatten().partition_result();
        (grouped(changing), kept)
    }

    pub(super) fn supplied(&self) -> impl Iterator<Item = (Address, String)> {
        let joined = self.state.joined_meshes().filter(|(.., request, _)| request.address.is_none());
        let joined = joined.map(|(machine, mesh, request, _)| (membership(machine, mesh), format!("the client of {} changes this key itself", request.mesh)));
        joined.filter(|(address, _)| self.includes(address))
    }
}

impl OpenRotation {
    pub(super) async fn change_mesh_keys(&self, claimed: &Claimed<'_>) -> Result<(), DeploymentError> {
        for (mesh, members) in &self.credentials.meshes {
            let changing = async || {
                let (audience, mut kept) = (Audience::open(claimed, *mesh, &claimed.state()).await, BTreeMap::new());
                for (machine, former) in members {
                    kept.extend(audience.change_key(claimed, machine, former).await?.map(|reason| (audience.address(machine), reason)));
                }
                let state = claimed.state();
                let network = members.iter().any(|(machine, former)| audience.has_changed(&state, machine, former)).then(|| audience.network(&state)).transpose()?;
                let unheard = OptionFuture::from(network.as_ref().map(Network::connect)).await.unwrap_or_default();
                let untold = audience.members.iter().filter(|member| !audience.reachable_later.contains(*member)).filter_map(|member| {
                    let error = Report::new(unheard.get(member.name().as_ref())?);
                    Some((audience.address(member), format!("it does not know the new keys of its mesh yet, and hears them from the next `apply` that reaches it: {error}")))
                });
                let revising = Self::revise(claimed.claim, |_, rotation| {
                    rotation.credentials.meshes.remove(mesh);
                    rotation.progress.addresses.retain(|address| !kept.contains_key(address));
                    rotation.progress.unsupported.extend(untold.chain(kept));
                });
                revising.await
            };
            claimed.run.bounded(changing).await?;
        }
        Ok(())
    }
}

pub(super) fn membership(machine: &Name, mesh: Uuid) -> Address { StepKind::Membership(machine, &mesh).into() }
