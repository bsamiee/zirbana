//! Removal of what a session label holds, which the session process runs 10 seconds after that label's last connection closed (decision 248).

use core::time::Duration;
use std::collections::HashMap;

use bollard::errors::Error;
use bollard::query_parameters::{ListContainersOptions, ListNetworksOptions, ListVolumesOptions, RemoveContainerOptions, RemoveVolumeOptions};
use futures::{StreamExt as _, stream};
use nonempty_collections::NEVec;
use tokio::time;
use zirbana_planner::docker::{ENGINE, SESSION};

use super::{Docker, DriverError, gone};

/// Removes every container, then every network, then every volume a session label and this engine's version label hold (decision 248).
///
/// A container goes by force with its anonymous volumes, and each object is tried whatever another's removal answered.
///
/// The whole removal is tried up to 10 times one second apart while it fails, and each failure of the last try is returned, which leaves the rest
/// to `tend` (decision 248), and an older daemon's refusal is returned at once, since no later try changes it. An object Docker answers 404 for
/// is gone already, as a container with `AutoRemove` is once it stops. The version keeps one engine's session process from removing what another
/// engine's holds under the same label, since a label names a test runner and the socket names a version (decisions 242 and 246).
pub async fn removed(docker: &Docker, label: &str) -> Result<(), NEVec<DriverError>> {
    const TRIES: usize = 10;
    /// The failure of a kind's listing, or of the removal of each object it lists by id or name, every object tried.
    async fn each(listed: Result<Vec<Result<String, DriverError>>, Error>, removal: impl AsyncFn(String) -> Result<(), Error>) -> Result<(), NEVec<DriverError>> {
        let failed = stream::iter(listed.map_err(DriverError::from)?).then(async |object| Ok::<_, DriverError>(gone(removal(object?).await)?)).filter_map(async |removed| removed.err());
        NEVec::try_from_vec(failed.collect().await).map_or(Ok(()), Err)
    }
    let filters = Some(HashMap::from([("label".to_owned(), vec![format!("{SESSION}={label}"), format!("{ENGINE}={}", env!("CARGO_PKG_VERSION"))])]));
    let unanswered = |id: Option<String>, subject: String| id.ok_or(DriverError::Unanswered { subject });
    let once = async || {
        let forced = Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
        let containers = docker.list_containers(Some(ListContainersOptions { all: true, filters: filters.clone(), ..ListContainersOptions::default() })).await;
        let containers = containers.map(|listed| listed.into_iter().map(|container| unanswered(container.id, container.names.unwrap_or_default().join(", "))).collect());
        let containers = each(containers, async |id| docker.remove_container(&id, forced.clone()).await).await;
        let networks = docker.list_networks(Some(ListNetworksOptions { filters: filters.clone() })).await;
        let networks = networks.map(|listed| listed.into_iter().map(|network| unanswered(network.id, network.name.unwrap_or_else(|| format!("a network of `{label}`")))).collect());
        let networks = each(networks, async |id| docker.remove_network(&id).await).await;
        let volumes = docker.list_volumes(Some(ListVolumesOptions { filters: filters.clone() })).await.map(|listed| listed.volumes.into_iter().flatten().map(|volume| Ok(volume.name)).collect());
        let volumes = each(volumes, async |name| docker.remove_volume(&name, None::<RemoveVolumeOptions>).await).await;
        NEVec::try_from_vec([containers, networks, volumes].into_iter().filter_map(Result::err).flatten().collect()).map_or(Ok(()), Err)
    };
    let mut failed = once().await;
    for _ in 1..TRIES {
        match &failed {
            Err(failures) if !failures.iter().any(|failure| matches!(failure, DriverError::Outdated { message: _ })) => time::sleep(Duration::from_secs(1)).await,
            Err(_) | Ok(()) => break,
        }
        failed = once().await;
    }
    failed
}
