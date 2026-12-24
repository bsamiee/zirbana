use std::collections::{BTreeMap, BTreeSet};

use zirbana::errors::grouped;
use zirbana::network::Vpc;
use zirbana::reference::{Id, Kind};
use zirbana_machine::Machine;
use zirbana_machine::sysctl::{self, forwarding_key};

use super::Topology;
use crate::DeploymentError;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn reconcile_guest(topology: &Topology<'_>, ssh: &zirbana_ssh::Client, machine: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
    let mut networks = topology.provided();
    let Some((network, keys)) = networks.find_map(|network| Some((network, forwarded(network).remove(machine)?))) else { return Ok(()) };
    let (host, settings) = (Machine::from(ssh.clone()), keys.into_iter().map(|key| (key, "1".to_owned())).collect::<BTreeMap<_, _>>());
    if !sysctl::matches(&host, &settings).await? {
        sysctl::reconcile(&host, &topology.owner(network.id.name()).simple().to_string(), &settings).await?;
    }
    Ok(())
}

fn forwarded(network: &Vpc) -> BTreeMap<Id<{ Kind::Machine }>, BTreeSet<&'static str>> {
    grouped(network.subnets.iter().flat_map(|subnet| &subnet.routes).map(|route| (route.via.clone(), [forwarding_key(route.to)])))
}
