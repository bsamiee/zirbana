use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use serde::Deserialize;
use zirbana_docker::endpoint::{Daemon, Docker};
use zirbana_docker::error::DockerError;
use zirbana_document::environment::Target;
use zirbana_document::names::Name;
use zirbana_plan::placement::Placement;
use zirbana_ssh::connection::Connection;
use zirbana_ssh::exec::Privilege;

use crate::error::DeploymentError;

// --- [ORIGINS] -------------------------------------------------------------------------

#[derive(Deserialize)]
struct Interface {
    addr_info: Vec<Address>,
}

#[derive(Deserialize)]
struct Address {
    local: IpAddr,
    #[serde(default)]
    temporary: bool,
    #[serde(default)]
    deprecated: bool,
    #[serde(default)]
    tentative: bool,
    #[serde(default)]
    dadfailed: bool,
}

pub(crate) async fn origins(placement: &Placement, engines: &BTreeMap<Name, (Connection, Docker, Daemon)>, bound: NonZero<usize>) -> Result<BTreeMap<Name, IpAddr>, DeploymentError> {
    let Some(gateway) = placement.ingress.as_ref() else { return Ok(BTreeMap::new()) };
    let processes = placement
        .routes
        .iter()
        .filter_map(|route| match &route.route.target {
            Target::Process(process) => Some(process),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    let units = placement
        .routes
        .iter()
        .filter_map(|route| match &route.route.target {
            Target::Container(container) => Some(container),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    let hosts = placement
        .processes
        .iter()
        .filter(|run| processes.contains(&run.process))
        .flat_map(|run| run.on.iter().map(|(machine, _)| machine))
        .chain(placement.resources.containers.iter().filter(|container| units.contains(&container.id)).map(|container| &container.on))
        .filter(|machine| *machine != gateway)
        .collect::<BTreeSet<_>>();
    if hosts.is_empty() {
        return Ok(BTreeMap::new());
    }
    let connection = |machine: &Name| engines.get(machine).map(|(connection, ..)| connection).ok_or_else(|| super::refused(machine, "the routed host is unavailable"));
    let local = addresses(connection(gateway.name())?).await?;
    stream::iter(hosts)
        .map(async |machine| {
            let path = placement.path(gateway, machine).ok_or_else(|| super::refused(machine.name(), format!("no private route from ingress host {gateway}")))?;
            local
                .iter()
                .any(|address| path.source.contains(address))
                .then_some(())
                .ok_or_else(|| super::refused(gateway.name(), format!("the ingress host has no up interface in {} on {}", path.source, path.network)))?;
            let observed = addresses(connection(machine.name())?).await?;
            let address = path
                .address(observed.iter().copied())
                .ok_or_else(|| super::refused(machine.name(), format!("could not resolve the planned private origin in {} on {} from live addresses {observed:?}", path.destination, path.network)))?;
            Ok((machine.name().clone(), address))
        })
        .buffer_unordered(bound.get())
        .try_collect()
        .await
}

pub(crate) async fn addresses(connection: &Connection) -> Result<BTreeSet<IpAddr>, DeploymentError> {
    let native = connection.exec(["ip", "-json", "address", "show", "up"], &[], Privilege::Login).await.map_err(DockerError::from)?;
    let interfaces = serde_json::from_slice::<Vec<Interface>>(&native)?;
    Ok(interfaces
        .into_iter()
        .flat_map(|interface| interface.addr_info)
        .filter_map(|address| {
            let Address { local, temporary, deprecated, tentative, dadfailed } = address;
            (!(temporary || deprecated || tentative || dadfailed)).then_some(local)
        })
        .collect())
}
