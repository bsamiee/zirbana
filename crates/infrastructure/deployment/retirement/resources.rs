use std::collections::BTreeSet;

use itertools::Itertools;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Id, Kind};
use zirbana_docker::{Docker, Project};
use zirbana_provisioning::claim::Shared;
use zirbana_provisioning::journal::Provisioning;
use zirbana_state::environment::Snapshot;
use zirbana_state::journal::{OperationAction, OperationTarget};

use super::report::{Effect, Location, Outcome};
use super::unavailable;
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::compute::AssetDetails;
use crate::accounts::requirements::{Scope, required};
use crate::host::Host;
use crate::network::Topology;
use crate::record::{Deployed, origin};

// --- [DISCOVERY] -----------------------------------------------------------------------

pub(crate) async fn undeclared(state: &Snapshot<Deployed>, named: &Environment, hosted: &BTreeSet<Name>, accounts: &Accounts, project: &Project) -> Result<Vec<OperationTarget>, DeploymentError> {
    let network = |name: &Name| named.networks.iter().find(|network| network.name == *name && network.provider.is_some());
    let declared = |target: &OperationTarget| match target {
        OperationTarget::VirtualNetwork(name) => network(name).is_some(),
        OperationTarget::Subnet { network: name, subnet } => network(name).is_some_and(|network| network.subnets.iter().any(|held| held.cidr == *subnet)),
        OperationTarget::Nat { network: name, subnet } => network(name).is_some_and(|network| network.subnets.iter().any(|held| held.cidr == *subnet && held.nat.is_some())),
        OperationTarget::Peering { network: left, peer: right } => network(left).zip(network(right)).is_some_and(|(first, second)| first.peers.contains(right) || second.peers.contains(left)),
        OperationTarget::Disk(_) | OperationTarget::Snapshot(_) | OperationTarget::Address(_) | OperationTarget::Image(_) =>
            named.machine_assets.0.iter().any(|asset| OperationTarget::from(asset.key()) == *target),
        OperationTarget::Tunnel { .. } => false,
        OperationTarget::ManagedDatabase(name) => hosted.contains(name),
        _ => true,
    };
    let journal = state.journal();
    let candidates = journal.iter().filter(|(id, _)| !declared(&id.target) && journal.current(&id.target).is_some_and(|(latest, _)| latest == *id));
    let mut unused = Vec::new();
    for (id, _) in candidates {
        if let OperationTarget::Tunnel { account, name } = &id.target
            && project.to_string() == *name
            && crate::ingress::edge::account_client(named, accounts, *account).await?.is_some()
        {
            continue;
        }
        unused.push(id.target.clone());
    }
    unused.sort_by_key(rank);
    Ok(unused)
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
        let (mut effects, mut outcomes, mut defaults) = (Vec::new(), Vec::new(), Vec::new());
        for target in undeclared(state, self.named, hosted, self.accounts, self.project).await? {
            if self.is_default_subnet(state, &target) {
                defaults.push(target);
                continue;
            }
            match self.effect(state, &target, data, &outcomes).await {
                Ok(Ok(effect)) => effects.push((target, effect)),
                Ok(Err(reason)) => outcomes.push(Outcome::Kept { target, reason }),
                Err(error @ DeploymentError::Store(_)) => return Err(error),
                Err(error) => outcomes.push(unavailable(Location::Native(target), error)),
            }
        }
        let retained = defaults.into_iter().filter(|subnet| !effects.iter().any(|(target, _)| depends_on(subnet, target)));
        outcomes.extend(retained.map(|target| Outcome::Kept { target, reason: "the default subnet belongs to its network".to_owned() }));
        let unknown = data.iter().filter(|name| !effects.iter().any(|(target, _)| target.to_string() == **name)).join(", ");
        if !unknown.is_empty() {
            let reason = format!(
                "only retained data can be selected for deletion. Retained resources include {}",
                outcomes.iter().filter_map(|outcome| if let Outcome::Kept { target, .. } = outcome { Some(target) } else { None }).join(", ")
            );
            return Err(DeploymentError::Destination { name: unknown, reason });
        }
        Ok((effects, outcomes))
    }

    async fn effect(&self, state: &Snapshot<Deployed>, target: &OperationTarget, data: &BTreeSet<String>, outcomes: &[Outcome]) -> Result<Result<Effect, String>, DeploymentError> {
        let Some((id, created)) = origin(state, target) else { return Ok(Err("it has no recorded origin".to_owned())) };
        if created.outcome().is_none() {
            return Ok(Err("the provider has not confirmed its creation or adoption".to_owned()));
        }
        if id.action == OperationAction::Adopt && !matches!(target, OperationTarget::Disk(_)) {
            return Ok(Err("this environment did not create it".to_owned()));
        }
        if let Some(machine) = self.occupant(state, target) {
            return Ok(Err(format!("machine {machine} runs in it")));
        }
        let mut held = outcomes.iter().filter_map(|outcome| match outcome {
            Outcome::Kept { target: retained, .. } | Outcome::Unavailable { location: Location::Native(retained), .. } => Some(retained),
            _ => None,
        });
        let is_data = matches!(target, OperationTarget::Disk(_) | OperationTarget::Snapshot(_) | OperationTarget::Image(_) | OperationTarget::ManagedDatabase(_));
        let (resource, attached) = match target {
            OperationTarget::VirtualNetwork(_) if let Some(dependent) = held.find(|retained| depends_on(retained, target)) => return Ok(Err(format!("{dependent} remains"))),
            OperationTarget::Disk(_) | OperationTarget::Snapshot(_) | OperationTarget::Image(_) | OperationTarget::Address(_) => {
                let found = crate::storage::find(self.recorded, self.accounts, state, target).await?;
                if matches!(found.as_ref().map(|asset| &asset.observed), Some(AssetDetails::Address(address)) if !address.release_supported) {
                    return Ok(Err("the provider cannot identify this address reservation for release".to_owned()));
                }
                let attached = found.as_ref().and_then(|found| found.observed.attachments().first()).map(|attached| attached.machine.clone());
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

    pub(super) async fn remove<'docker>(
        &self,
        target: &OperationTarget,
        dockers: impl IntoIterator<Item = &'docker Docker>,
        run: &Provisioning<Shared<'_, '_, Deployed>>,
    ) -> Result<Uuid, DeploymentError> {
        match target {
            OperationTarget::Disk(_) | OperationTarget::Snapshot(_) | OperationTarget::Image(_) | OperationTarget::Address(_) =>
                Box::pin(crate::storage::remove(self.recorded, self.accounts, target, run)).await,
            OperationTarget::ManagedDatabase(_) => crate::hosted::remove(self.accounts, target, run).await,
            OperationTarget::Tunnel { .. } => crate::ingress::edge::remove((self.recorded, self.project), self.accounts, dockers, target, run).await,
            _ => Box::pin(self.topology().remove(target, run)).await,
        }
    }
}

fn depends_on(resource: &OperationTarget, target: &OperationTarget) -> bool {
    match (resource, target) {
        (OperationTarget::Subnet { network, .. }, OperationTarget::VirtualNetwork(name)) => network == name,
        (OperationTarget::Peering { network, peer }, OperationTarget::VirtualNetwork(name)) => network == name || peer == name,
        _ => false,
    }
}

pub(super) async fn accounts(document: &Document, named: &Environment, recorded: &Environment, state: &Snapshot<Deployed>, host: &Host) -> Result<Accounts, DeploymentError> {
    let databases = state.journal().iter().filter_map(|(id, _)| match &id.target {
        OperationTarget::ManagedDatabase(name) => Some(name),
        _ => None,
    });
    let offerings = databases
        .unique()
        .filter_map(|name| {
            crate::hosted::configuration(state, &OperationTarget::ManagedDatabase(name.clone()))
                .transpose()
                .map(|result| result.map(|spec| (name, zirbana::hosting::HostedService::DigitaloceanPostgres(spec.provider))))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut wanted = required(document, recorded, Scope::Deploy(offerings.iter().map(|(name, offering)| (*name, offering)).collect()));
    wanted.extend(required(document, named, Scope::Access));
    let (held, _, native) = crate::inventory::load_inputs(document, recorded, wanted, host).await;
    Ok(Accounts::new(&held.names, native))
}
