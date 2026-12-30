use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_mesh_networks::Membership;
use zirbana_mesh_networks::wireguard::{ChangedKey, Network};

use super::{OpenRotation, OutOfService, selects};
use crate::DeploymentError;
use crate::changes::machine_address;
use crate::host::Run;
use crate::machines::connections::Connections;
use crate::operator::Operator;
use crate::state::work::Outputs;
use crate::state::work::meshes::MembershipRequest;
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

struct Audience {
    mesh: Uuid,
    members: BTreeSet<Id<{ Kind::Machine }>>,
    machines: BTreeMap<Id<{ Kind::Machine }>, zirbana_machine::Machine>,
    reachable_later: BTreeSet<Id<{ Kind::Machine }>>,
}

impl Audience {
    async fn open(connections: &Connections<'_>, mesh: Uuid, state: &Snapshot) -> Self {
        let connected = state.wireguard(mesh).into_iter().flat_map(|(network, _)| network.members.keys());
        let members = connected.filter(|member| state.membership(member.name(), mesh).is_some()).cloned().collect::<BTreeSet<_>>();
        let machines = connections.reach(&members, state).await;
        let down = members.iter().filter(|member| state.is_down(member.name())).filter_map(|member| connections.declared(member, state));
        let returning = join_all(down.map(async |machine| connections.answers_outside_meshes(machine, state).await.then(|| machine.id.clone()))).await;
        Self { mesh, members, machines, reachable_later: returning.into_iter().flatten().collect() }
    }

    fn address(&self, member: &Id<{ Kind::Machine }>) -> Address { machine_address(member.name(), Some(Segment::Mesh(self.mesh))) }

    fn network(&self, state: &Snapshot) -> Result<Network, DeploymentError> {
        let (declared, hosts) = state.wireguard(self.mesh).ok_or(DeploymentError::Unresolved("the WireGuard network is absent from the deployment record"))?;
        declared.among(|member| self.members.contains(member)).network((self.mesh, declared.ranges(self.mesh, state)), hosts, state, &self.machines)
    }

    // --- [REFUSALS]

    fn exemption(&self, machine: &Id<{ Kind::Machine }>, away: &OutOfService) -> Option<String> {
        let unconnected = || (!self.members.contains(machine)).then(|| "its mesh does not connect it yet, which the next `apply` does".to_owned());
        let silent = || (!self.machines.contains_key(machine)).then(|| OutOfService::reason("silent"));
        away.exemption(machine.name()).or_else(unconnected).or_else(silent)
    }

    fn cut_off(&self, is_unheard: impl Fn(&Id<{ Kind::Machine }>) -> bool) -> Option<String> {
        let mut losing = self.members.iter().filter(|member| is_unheard(member) && !self.reachable_later.contains(*member)).peekable();
        losing.peek().is_some().then(|| format!("{} cannot hear of its next key now and would lose the connection to it. Rotate it again once they answer", losing.format(", ")))
    }

    // --- [KEYS]

    fn has_changed(&self, state: &Snapshot, (machine, former): (&Id<{ Kind::Machine }>, &Membership)) -> bool {
        state.membership(machine.name(), self.mesh).is_none_or(|joined| joined.membership.member != former.member)
    }

    async fn change_key(&self, (claim, away): (&Claim, &OutOfService), (machine, former): (&Id<{ Kind::Machine }>, &Membership)) -> Result<Option<String>, DeploymentError> {
        let state = claim.state();
        if self.has_changed(&state, (machine, former)) {
            return Ok(None);
        }
        if let Some(reason) = self.exemption(machine, away) {
            return Ok(Some(reason));
        }
        let network = self.network(&state)?;
        claim.admit().await?;
        let change = match network.change_key(former).await {
            Ok(change) => change,
            Err(error) => return Ok(Some(format!("its next key is not ready: {}", Report::new(error)))),
        };
        if let Some(reason) = self.cut_off(|member| change.unheard.contains_key(member.name().as_ref())) {
            return Ok(Some(reason));
        }
        let changed = change.complete().await;
        let ChangedKey { membership, .. } = changed.map_err(|error| DeploymentError::from(error).during("put the next key of its mesh into use").at(machine))?;
        let address = self.address(machine);
        let recording = claim.record(&address, |record| {
            if let Some(Outputs::Membership(joined)) = record.outputs_mut().map(|outputs| &mut outputs.values) {
                joined.membership = membership;
            }
        });
        recording.await?;
        Ok(None)
    }

    async fn change_keys(&self, claimed: (&Claim, &OutOfService), members: &BTreeMap<Id<{ Kind::Machine }>, Membership>) -> Result<KeptKeys, DeploymentError> {
        let changing = stream::iter(members).then(async |(machine, former)| Ok::<_, DeploymentError>((self.address(machine), self.change_key(claimed, (machine, former)).await?)));
        let outcomes = changing.try_collect::<Vec<_>>().await?;
        let state = claimed.0.state();
        let network = members.iter().any(|member| self.has_changed(&state, member)).then(|| self.network(&state)).transpose()?;
        let unheard = OptionFuture::from(network.as_ref().map(Network::connect)).await.unwrap_or_default();
        let untold = self.members.iter().filter(|member| !self.reachable_later.contains(*member)).filter_map(|member| {
            let error = Report::new(unheard.get(member.name().as_ref())?);
            Some((self.address(member), format!("it does not know the new keys of its mesh yet, and hears them from the next `apply` that reaches it: {error}")))
        });
        Ok(KeptKeys { former: outcomes.into_iter().filter_map(|(address, reason)| Some((address, reason?))).collect(), untold: untold.collect() })
    }
}

struct KeptKeys {
    former: BTreeMap<Address, String>,
    untold: BTreeMap<Address, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn discover(
    connections: &Connections<'_>,
    (state, away): (&Snapshot, &OutOfService),
    requested: &BTreeSet<Address>,
) -> (BTreeMap<Uuid, BTreeMap<Id<{ Kind::Machine }>, Membership>>, BTreeMap<Address, String>) {
    let joined = state.joined_meshes().filter(|(.., request, _)| matches!(request, MembershipRequest::Wireguard { .. }));
    let selected = joined.filter_map(|(name, mesh, _, joined)| {
        let machine = connections.environment.machines.iter().find(|machine| machine.id.name() == name)?;
        selects(requested, &machine_address(name, Some(Segment::Mesh(mesh)))).then_some((mesh, (&machine.id, &joined.membership)))
    });
    let reading = selected.into_group_map().into_iter().map(async |(mesh, members)| {
        let audience = Audience::open(connections, mesh, state).await;
        let is_silent = |member: &Id<{ Kind::Machine }>| !audience.machines.contains_key(member);
        let judged = members.into_iter().map(|(machine, membership)| match audience.exemption(machine, away).or_else(|| audience.cut_off(is_silent)) {
            Some(reason) => Err((audience.address(machine), reason)),
            None => Ok((mesh, [(machine.clone(), Membership { name: machine.name().to_string(), ..membership.clone() })])),
        });
        judged.collect::<Vec<_>>()
    });
    let (changing, kept): (Vec<_>, BTreeMap<_, _>) = join_all(reading).await.into_iter().flatten().partition_result();
    (grouped(changing), kept)
}

pub(super) fn supplied(state: &Snapshot, requested: &BTreeSet<Address>) -> impl Iterator<Item = (Address, String)> {
    let joined = state.joined_meshes().filter_map(|(machine, mesh, request, _)| match request {
        MembershipRequest::Account(account) => Some((machine_address(machine, Some(Segment::Mesh(mesh))), format!("the client of {account} changes this key itself"))),
        MembershipRequest::Wireguard { .. } => None,
    });
    joined.filter(move |(address, _)| selects(requested, address))
}

pub(super) async fn change_keys(run: &Run, operator: &Operator<'_>, named: &Environment, claim: &Claim, away: &OutOfService) -> Result<(), DeploymentError> {
    let connections = operator.connections(named);
    let meshes = OpenRotation::recorded(&claim.state()).ok_or(OpenRotation::ABSENT)?.credentials.meshes;
    for (mesh, members) in meshes {
        let changing = async || Audience::open(&connections, mesh, &claim.state()).await.change_keys((claim, away), &members).await;
        let KeptKeys { former, untold } = run.bounded(changing).await?;
        let revising = OpenRotation::revise(claim, |rotation| {
            rotation.credentials.meshes.remove(&mesh);
            rotation.progress.addresses.retain(|address| !former.contains_key(address));
            rotation.progress.unsupported.extend(untold.into_iter().chain(former));
        });
        revising.await?;
    }
    Ok(())
}
