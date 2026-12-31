use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, TryStreamExt, stream};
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
use crate::network::meshes::Peers;
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::work::Outputs;
use crate::state::work::meshes::MembershipRequest;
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
        let down = members.iter().filter(|member| state.is_down(member.name())).filter_map(|member| operator.declared_machine(member, state));
        let returning = join_all(down.map(async |machine| operator.answers_outside_meshes(machine, state).await.then(|| machine.id.clone()))).await;
        Self { mesh, members, machines, reachable_later: returning.into_iter().flatten().collect() }
    }

    fn address(&self, member: &Id<{ Kind::Machine }>) -> Address { membership(member.name(), self.mesh) }

    fn network(&self, state: &Snapshot) -> Result<Network, DeploymentError> {
        let peers = state.mesh(self.mesh).wireguard().ok_or(DeploymentError::Unresolved("the WireGuard network is absent from the deployment record"))?;
        Peers { machines: self.machines.clone(), ..peers.among(|member| self.members.contains(member)) }.network()
    }

    // --- [REFUSALS]

    fn unreached(&self, machine: &Id<{ Kind::Machine }>) -> Option<String> {
        let unconnected = (!self.members.contains(machine)).then(|| "its mesh does not connect it yet, which the next `apply` does".to_owned());
        unconnected.or_else(|| (!self.machines.contains_key(machine)).then(|| keeps("silent")))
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
        if let Some(reason) = exemption(&state, machine).or_else(|| self.unreached(machine)) {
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
        let address = self.address(machine);
        let recording = claimed.claim.record(&address, |record| {
            if let Some(Outputs::Membership(joined)) = record.outputs_mut().map(|outputs| &mut outputs.values) {
                joined.membership = membership;
            }
        });
        recording.await?;
        Ok(None)
    }

    async fn change_keys(&self, claimed: &Claimed<'_>, members: &BTreeMap<Id<{ Kind::Machine }>, Membership>) -> Result<(), DeploymentError> {
        let changing = stream::iter(members).then(async |(machine, former)| Ok::<_, DeploymentError>((self.address(machine), self.change_key(claimed, machine, former).await?)));
        let outcomes = changing.try_collect::<Vec<_>>().await?;
        let state = claimed.state();
        let network = members.iter().any(|(machine, former)| self.has_changed(&state, machine, former)).then(|| self.network(&state)).transpose()?;
        let unheard = OptionFuture::from(network.as_ref().map(Network::connect)).await.unwrap_or_default();
        let untold = self.members.iter().filter(|member| !self.reachable_later.contains(*member)).filter_map(|member| {
            let error = Report::new(unheard.get(member.name().as_ref())?);
            Some((self.address(member), format!("it does not know the new keys of its mesh yet, and hears them from the next `apply` that reaches it: {error}")))
        });
        let kept = outcomes.into_iter().filter_map(|(address, reason)| Some((address, reason?))).collect::<BTreeMap<_, _>>();
        let revising = OpenRotation::revise(claimed.claim, |rotation| {
            rotation.credentials.meshes.remove(&self.mesh);
            rotation.progress.addresses.retain(|address| !kept.contains_key(address));
            rotation.progress.unsupported.extend(untold.chain(kept));
        });
        revising.await.map(drop)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Selection<'_> {
    pub(super) async fn memberships(&self) -> (BTreeMap<Uuid, BTreeMap<Id<{ Kind::Machine }>, Membership>>, BTreeMap<Address, String>) {
        let joined = self.state.joined_meshes().filter(|(.., request, _)| matches!(request, MembershipRequest::Wireguard { .. }));
        let selected = joined.filter_map(|(name, mesh, _, joined)| {
            let machine = self.operator.find::<Machine>(name)?;
            self.includes(&membership(name, mesh)).then_some((mesh, (&machine.id, &joined.membership)))
        });
        let reading = selected.into_group_map().into_iter().map(async |(mesh, members)| {
            let audience = Audience::open(self.operator, mesh, self.state).await;
            let is_silent = |member: &Id<{ Kind::Machine }>| !audience.machines.contains_key(member);
            let judged = members.into_iter().map(|(machine, membership)| match self.exemption(machine).or_else(|| audience.unreached(machine)).or_else(|| audience.cut_off(is_silent)) {
                Some(reason) => Err((audience.address(machine), reason)),
                None => Ok((mesh, [(machine.clone(), Membership { name: machine.name().to_string(), ..membership.clone() })])),
            });
            judged.collect::<Vec<_>>()
        });
        let (changing, kept): (Vec<_>, BTreeMap<_, _>) = join_all(reading).await.into_iter().flatten().partition_result();
        (grouped(changing), kept)
    }

    pub(super) fn supplied(&self) -> impl Iterator<Item = (Address, String)> {
        let joined = self.state.joined_meshes().filter_map(|(machine, mesh, request, _)| match request {
            MembershipRequest::Account(account) => Some((membership(machine, mesh), format!("the client of {account} changes this key itself"))),
            MembershipRequest::Wireguard { .. } => None,
        });
        joined.filter(|(address, _)| self.includes(address))
    }
}

pub(super) fn membership(machine: &Name, mesh: Uuid) -> Address { StepKind::Membership(machine, &mesh).into() }

pub(super) async fn change_keys(claimed: &Claimed<'_>, meshes: &BTreeMap<Uuid, BTreeMap<Id<{ Kind::Machine }>, Membership>>) -> Result<(), DeploymentError> {
    for (mesh, members) in meshes {
        claimed.run.bounded(async || Audience::open(claimed, *mesh, &claimed.state()).await.change_keys(claimed, members).await).await?;
    }
    Ok(())
}
