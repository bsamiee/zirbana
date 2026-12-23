use std::collections::BTreeSet;

use itertools::Itertools;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Id, Kind};
use zirbana::route::Edge;
use zirbana_docker::{Docker, Project};
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};

use super::report::{Effect, Location, Outcome};
use super::unavailable;
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::compute::AssetDetails;
use crate::accounts::requirements::{Scope, required};
use crate::host::Host;
use crate::network::Topology;
use crate::record::Deployed;

// --- [DISCOVERY] -----------------------------------------------------------------------

pub(crate) fn undeclared<'state>(state: &'state Snapshot<Deployed>, named: &Environment, hosted: &BTreeSet<Name>) -> Vec<&'state OperationTarget> {
    let network = |name: &Name| named.networks.iter().find(|network| network.name == *name && network.provider.is_some());
    let declared = |target: &OperationTarget| match target {
        OperationTarget::VirtualNetwork(name) => network(name).is_some(),
        OperationTarget::Subnet { network: name, subnet } => network(name).is_some_and(|network| network.subnets.iter().any(|held| held.cidr == *subnet)),
        OperationTarget::Nat { network: name, subnet } => network(name).is_some_and(|network| network.subnets.iter().any(|held| held.cidr == *subnet && held.nat.is_some())),
        OperationTarget::Peering { network: left, peer: right } => network(left).zip(network(right)).is_some(),
        OperationTarget::Disk(_) | OperationTarget::Snapshot(_) | OperationTarget::Address(_) | OperationTarget::Image(_) =>
            named.machine_assets.0.iter().any(|asset| OperationTarget::from(asset.key()) == *target),
        OperationTarget::Tunnel { .. } => named.routes.iter().any(|route| matches!(route.edge, Some(Edge::Tunnel(_)))),
        OperationTarget::ManagedDatabase(name) => hosted.contains(name),
        _ => true,
    };
    let targets = state.journal().iter().map(|(id, _)| &id.target).filter(|target| !declared(target));
    targets.unique_by(|target| target.to_string()).filter(|target| state.journal().current(target).is_some()).sorted_by_key(|target| rank(target)).collect()
}

const fn rank(target: &OperationTarget) -> u8 {
    match target {
        OperationTarget::Tunnel { .. } => 0,
        OperationTarget::ManagedDatabase(_) => 1,
        OperationTarget::Image(_) | OperationTarget::Snapshot(_) => 2,
        OperationTarget::Disk(_) => 3,
        OperationTarget::Address(_) => 4,
        OperationTarget::Peering { .. } => 5,
        OperationTarget::Nat { .. } => 6,
        OperationTarget::Subnet { .. } => 7,
        _ => 8,
    }
}

#[derive(Clone, Copy)]
pub(super) struct Resources<'recorded> {
    pub(super) project: &'recorded Project,
    pub(super) backend: &'recorded Name,
    pub(super) named: &'recorded Environment,
    pub(super) recorded: &'recorded Environment,
    pub(super) accounts: &'recorded Accounts,
}

impl Resources<'_> {
    const fn topology(&self) -> Topology<'_> { Topology { backend: self.backend, environment: self.recorded, accounts: self.accounts } }

    pub(super) async fn discover(&self, state: &Snapshot<Deployed>, hosted: &BTreeSet<Name>, data: &BTreeSet<String>) -> Result<(Vec<(OperationTarget, Effect)>, Vec<Outcome>), DeploymentError> {
        let (mut effects, mut outcomes) = (Vec::new(), Vec::new());
        for target in undeclared(state, self.named, hosted) {
            let kept = |reason: String| Outcome::Kept { target: target.clone(), reason };
            if self.is_default_subnet(state, target) {
                continue;
            }
            match self.effect(state, target, data).await {
                Ok(Ok(effect)) => effects.push((target.clone(), effect)),
                Ok(Err(reason)) => outcomes.push(kept(reason)),
                Err(error @ DeploymentError::Store(_)) => return Err(error),
                Err(error) => outcomes.push(unavailable(Location::Native(target.clone()), error)),
            }
        }
        let holding = |held: &OperationTarget, target: &OperationTarget| matches!((held, target), (OperationTarget::Subnet { network, .. }, OperationTarget::VirtualNetwork(name)) if network == name);
        let held = outcomes.iter().filter_map(|outcome| match outcome {
            Outcome::Kept { target, .. } | Outcome::Unavailable { location: Location::Native(target), .. } => Some(target.clone()),
            _ => None,
        });
        let held = held.collect::<Vec<_>>();
        let (effects, blocked): (Vec<_>, Vec<_>) = effects.into_iter().partition(|(target, _)| !held.iter().any(|held| holding(held, target)));
        outcomes.extend(blocked.into_iter().map(|(target, _)| Outcome::Kept { target, reason: "one of its subnets stays".to_owned() }));
        let unknown = data.iter().filter(|name| !effects.iter().any(|(target, _)| target.to_string() == **name)).join(", ");
        if !unknown.is_empty() {
            let reason = format!(
                "it is no kept data this plan can delete. The plan keeps {}",
                outcomes.iter().filter_map(|outcome| if let Outcome::Kept { target, .. } = outcome { Some(target) } else { None }).join(", ")
            );
            return Err(DeploymentError::Destination { name: unknown, reason });
        }
        Ok((effects, outcomes))
    }

    async fn effect(&self, state: &Snapshot<Deployed>, target: &OperationTarget, data: &BTreeSet<String>) -> Result<Result<Effect, String>, DeploymentError> {
        let journal = state.journal();
        let created =
            journal.latest_where(target, |id, held| matches!(id.action, OperationAction::Create | OperationAction::Capture) && !matches!(held.outcome(), Some(OperationOutcome::Rejected { .. })));
        let borrowed = created.is_none() && !matches!(target, OperationTarget::Disk(_));
        if borrowed {
            return Ok(Err("this environment did not create it".to_owned()));
        }
        if let Some(machine) = self.occupant(state, target) {
            return Ok(Err(format!("machine {machine} runs in it")));
        }
        let is_data = matches!(target, OperationTarget::Disk(_) | OperationTarget::Snapshot(_) | OperationTarget::Image(_) | OperationTarget::ManagedDatabase(_));
        let (resource, attached) = match target {
            OperationTarget::Disk(_) | OperationTarget::Snapshot(_) | OperationTarget::Image(_) | OperationTarget::Address(_) => {
                let found = crate::storage::find(self.recorded, self.accounts, state, target).await?;
                let attached = found.as_ref().and_then(|found| found.observed.attachments()).and_then(|attached| attached.first()).map(|attached| attached.machine.clone());
                let described = found.map(|found| match found.observed {
                    AssetDetails::Address(address) => address.ip.map_or(found.identity.id, |ip| ip.to_string()),
                    AssetDetails::Disk(disk) => disk.bytes.map_or_else(|| found.identity.id.clone(), |bytes| format!("{} of {}", found.identity.id, bytesize::ByteSize(bytes))),
                    AssetDetails::Snapshot | AssetDetails::Image => found.identity.id,
                });
                (described, attached)
            }
            OperationTarget::ManagedDatabase(_) => (crate::hosted::find(self.accounts, state, target).await?.map(|server| server.id), None),
            OperationTarget::Tunnel { .. } => (crate::ingress::edge::find(self.recorded, self.accounts, state, target).await?.map(|(_, tunnel)| tunnel.id.to_string()), None),
            _ => (self.topology().find(state, target).await?, None),
        };
        Ok(match (resource, attached) {
            (Some(_), Some(machine)) => Err(format!("it is attached to machine {machine}")),
            (Some(resource), None) if is_data && !data.contains(&target.to_string()) => Err(format!("it holds data ({resource}). Name `{target}` to delete it")),
            (resource, _) => Ok(Effect::Resource { resource }),
        })
    }

    fn occupant(&self, state: &Snapshot<Deployed>, target: &OperationTarget) -> Option<Name> {
        let retiring = |machine: &Id<{ Kind::Machine }>| self.named.retire_machines.iter().any(|request| request.machine == *machine);
        let subnets = self.recorded.networks.iter().flat_map(|network| network.subnets.iter().map(move |subnet| (network, subnet)));
        let members = subnets.filter(|(network, subnet)| match target {
            OperationTarget::VirtualNetwork(name) => network.name == *name,
            OperationTarget::Subnet { network: name, subnet: prefix } => network.name == *name && subnet.cidr == *prefix,
            _ => false,
        });
        members.flat_map(|(_, subnet)| &subnet.machines).find(|machine| state.contents.servers.contains_key(machine.name()) && !retiring(machine)).map(|machine| machine.name().clone())
    }

    fn is_default_subnet(&self, state: &Snapshot<Deployed>, target: &OperationTarget) -> bool {
        let OperationTarget::Subnet { network, subnet } = target else { return false };
        let stated = self.recorded.networks.iter().filter(|held| held.name == *network).flat_map(|held| &held.subnets).any(|held| held.cidr == *subnet && held.existing.is_some());
        !stated && state.journal().current(target).is_some_and(|(id, _)| id.action == OperationAction::Adopt)
    }

    // --- [REMOVAL]

    pub(super) async fn remove<'docker>(
        &self,
        target: &OperationTarget,
        dockers: impl IntoIterator<Item = &'docker Docker>,
        claim: &mut Claim<'_, Deployed>,
        (revision, deadline): (Revision, tokio::time::Instant),
    ) -> Result<OperationId, DeploymentError> {
        match target {
            OperationTarget::Disk(_) | OperationTarget::Snapshot(_) | OperationTarget::Image(_) | OperationTarget::Address(_) =>
                crate::storage::remove(self.recorded, self.accounts, target, claim, (revision, deadline)).await,
            OperationTarget::ManagedDatabase(_) => crate::hosted::remove(self.accounts, target, claim, (revision, deadline)).await,
            OperationTarget::Tunnel { .. } => crate::ingress::edge::remove((self.recorded, self.project), self.accounts, dockers, target, (claim, revision)).await,
            _ => Box::pin(self.topology().remove(target, claim, revision, deadline)).await,
        }
    }
}

pub(super) async fn accounts(document: &Document, recorded: &Environment, state: &Snapshot<Deployed>, host: &Host) -> Accounts {
    let forms = state.journal().iter().filter_map(|(id, entry)| match &id.target {
        OperationTarget::ManagedDatabase(name) => Some((name, zirbana::service::Form::DigitaloceanPostgres(crate::hosted::request(entry).ok()??.1))),
        _ => None,
    });
    let forms = forms.collect::<Vec<_>>();
    let wanted = required(document, recorded, Scope::Deploy(forms.iter().map(|(name, form)| (*name, form)).collect()));
    let (held, _, native) = crate::inventory::load_inputs(document, recorded, wanted, host).await;
    Accounts::new(&held.names, native)
}
