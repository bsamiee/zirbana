//! The driver's half of a sweep of `tend` on this computer.
//!
//! What it lists of Docker by label and reads of the engine's folder of user scope, and the removals a sweep decides (decisions 229, 241, 248,
//! and 252).

use core::future;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::Path;

use bollard::query_parameters::{ListContainersOptions, ListNetworksOptions, ListVolumesOptions, RemoveContainerOptions, RemoveVolumeOptions};
use futures::{StreamExt as _, stream};
use nonempty_collections::NEVec;
use tokio::net::UnixStream;
use zirbana_document::Scope;
use zirbana_planner::docker::SESSION;
use zirbana_planner::supervisor::{Own, folder, kept};
use zirbana_planner::tend::{Observed, Sweep, listed};
use zirbana_resolver::Os;

use crate::docker::deadline::held;
use crate::docker::{Docker, DriverError, gone};

/// What a sweep reads of this computer under a home, with at most `bound` sockets tried at once.
///
/// Docker is listed by the planner's label filters, one listing after another, and a container two filters list is one. Each file of `deadlines`
/// is a deadline record by its container's name, each socket of `session` answers where a connect ends within one second, each folder of `engine`
/// is a copy by its version, and a job names a version where a file of the user's supervisor folder named under `zirbana.` holds that copy's path.
pub async fn observed(docker: &Docker, os: Os, home: &Path, bound: NonZero<usize>) -> Result<Observed, DriverError> {
    let filtered = |filter: String| Some(HashMap::from([("label".to_owned(), vec![filter])]));
    let mut containers = BTreeMap::new();
    for filter in listed() {
        let listing = docker.list_containers(Some(ListContainersOptions { all: true, filters: filtered(filter), ..ListContainersOptions::default() })).await?;
        containers.extend(listing.into_iter().filter_map(|container| Some((container.id.clone()?, container))));
    }
    let networks = docker.list_networks(Some(ListNetworksOptions { filters: filtered(SESSION.to_owned()) })).await?;
    let volumes = docker.list_volumes(Some(ListVolumesOptions { filters: filtered(SESSION.to_owned()) })).await?;
    // Each entry of a folder by its name with its kind, none where the folder does not exist, and none whose name opens with a dot, as a file a
    // write by rename stages does until it lands.
    let entries = async |place: &Path| {
        let mut read = match fs_err::tokio::read_dir(place).await {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            read => read?,
        };
        let mut found = Vec::new();
        while let Some(entry) = read.next_entry().await? {
            if let Some(name) = entry.file_name().to_str().filter(|name| !name.starts_with('.')) {
                found.push((name.to_owned(), entry.path(), entry.file_type().await?));
            }
        }
        io::Result::Ok(found)
    };
    let place = kept(Scope::User, home, Own::Folder);
    let mut deadlines = BTreeMap::new();
    for (name, file, _) in entries(&place.join("deadlines")).await?.into_iter().filter(|(_, _, kind)| kind.is_file()) {
        deadlines.extend(held(&file).await?.map(|record| (name, record)));
    }
    let sockets = entries(&place.join("session")).await?.into_iter().filter_map(|(name, path, _)| Some((name.strip_suffix(".sock")?.to_owned(), path)));
    let answered = stream::iter(sockets)
        .map(async |(version, path)| {
            #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "Decision 252: a socket that refuses a connect or gives no answer within one second is a dead session's"))]
            let answered = matches!(tokio::time::timeout(Duration::from_secs(1), UnixStream::connect(path)).await, Ok(Ok(_)));
            answered.then_some(version)
        })
        .buffer_unordered(bound.get())
        .filter_map(future::ready)
        .collect()
        .await;
    let copies = entries(&place.join("engine")).await?.into_iter().filter(|(_, _, kind)| kind.is_dir()).map(|(version, _, _)| version).collect::<BTreeSet<_>>();
    let mut jobs = Vec::new();
    for (_, path, _) in entries(&folder(os, Scope::User, home)).await?.into_iter().filter(|(name, _, kind)| kind.is_file() && name.starts_with("zirbana.")) {
        jobs.push(fs_err::tokio::read(path).await?);
    }
    let named = copies
        .iter()
        .filter(|version| {
            let copy = kept(Scope::User, home, Own::Engine { version });
            let copy = copy.as_os_str().as_encoded_bytes();
            jobs.iter().any(|job| job.windows(copy.len()).any(|window| window == copy))
        })
        .cloned()
        .collect();
    Ok(Observed { containers: containers.into_values().collect(), networks, volumes: volumes.volumes.unwrap_or_default(), deadlines, answered, copies, named })
}

/// Removes what a sweep decides under a home, with at most `bound` removals at once, each kind once the one before it ended with no failure.
///
/// Each container goes by force with its anonymous volumes, then each network, then each volume (decision 248), where an object Docker answers
/// 404 for is gone already, then each own copy's folder.
pub async fn cleared(docker: &Docker, home: &Path, sweep: Sweep, bound: NonZero<usize>) -> Result<(), NEVec<DriverError>> {
    async fn each(items: BTreeSet<String>, bound: NonZero<usize>, removal: impl AsyncFn(String) -> Result<(), DriverError>) -> Result<(), NEVec<DriverError>> {
        let failed = stream::iter(items).map(|item| removal(item)).buffer_unordered(bound.get()).filter_map(async |outcome| outcome.err()).collect().await;
        NEVec::try_from_vec(failed).map_or(Ok(()), Err)
    }
    let Sweep { containers, networks, volumes, copies } = sweep;
    let forced = Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
    each(containers, bound, async |id| Ok(gone(docker.remove_container(&id, forced.clone()).await).map(drop)?)).await?;
    each(networks, bound, async |id| Ok(gone(docker.remove_network(&id).await).map(drop)?)).await?;
    each(volumes, bound, async |name| Ok(gone(docker.remove_volume(&name, None::<RemoveVolumeOptions>).await).map(drop)?)).await?;
    let engine = kept(Scope::User, home, Own::Folder).join("engine");
    each(copies, bound, async |version| match fs_err::tokio::remove_dir_all(engine.join(version)).await {
        Err(gone) if gone.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => Ok(removed?),
    })
    .await
}
