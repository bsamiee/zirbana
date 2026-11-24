//! Removal of what a session label holds, which the session process runs 10 seconds after that label's last connection closed (decision 248).

use core::time::Duration;
use std::collections::HashMap;

use bollard::Docker;
use bollard::errors::Error;
use bollard::query_parameters::{ListContainersOptions, ListNetworksOptions, ListVolumesOptions, RemoveContainerOptions, RemoveVolumeOptions};
use futures::{TryStreamExt as _, stream};
use tokio::time;

use super::DriverError;

/// Removes every container holding a session label, by force with its anonymous volumes, then every network, then every volume of that label.
///
/// The whole removal is tried up to 10 times one second apart, and the last failure is returned, which leaves the rest to `tend` (decision
/// 248). An object Docker answers 404 for is gone already, as a container with `AutoRemove` is once it stops.
pub async fn removed(docker: &Docker, label: &str) -> Result<(), DriverError> {
    const TRIES: usize = 10;
    let filters = Some(HashMap::from([("label".to_owned(), vec![format!("zirbana.session={label}")])]));
    let gone = |removal: Result<(), Error>| match removal {
        Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
        removal => removal,
    };
    let once = async || {
        let containers = docker.list_containers(Some(ListContainersOptions { all: true, filters: filters.clone(), ..ListContainersOptions::default() })).await?;
        let forced = Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
        stream::iter(containers.into_iter().filter_map(|container| container.id).map(Ok)).try_for_each(async |id| gone(docker.remove_container(&id, forced.clone()).await)).await?;
        let networks = docker.list_networks(Some(ListNetworksOptions { filters: filters.clone() })).await?;
        stream::iter(networks.into_iter().filter_map(|network| network.id).map(Ok)).try_for_each(async |id| gone(docker.remove_network(&id).await)).await?;
        let volumes = docker.list_volumes(Some(ListVolumesOptions { filters: filters.clone() })).await?.volumes;
        stream::iter(volumes.into_iter().flatten().map(|volume| Ok(volume.name))).try_for_each(async |name| gone(docker.remove_volume(&name, None::<RemoveVolumeOptions>).await)).await
    };
    let mut tried = 1;
    loop {
        match once().await {
            Err(_) if tried < TRIES => {
                tried += 1;
                time::sleep(Duration::from_secs(1)).await;
            }
            outcome => break Ok(outcome?),
        }
    }
}
