use core::future::ready;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};

use bollard::query_parameters::{ListContainersOptions, ListNetworksOptions, ListVolumesOptions, RemoveContainerOptions, RemoveVolumeOptions};
use futures::{StreamExt as _, future, stream};
use nonempty_collections::NEVec;
use tokio::net::UnixStream;
use tokio::task;
use zirbana_planner::docker::Label;
use zirbana_planner::folder::{Own, Subfolder, kept};
use zirbana_planner::supervisor::{OWN, folder};
use zirbana_planner::tend::{Held, Observed, ROTATED, Sweep, Trim, listed};
use zirbana_types::{Os, Scope};

use crate::docker::{Docker, DriverError, deadline, gone};

async fn entries(place: &Path) -> io::Result<Vec<(String, PathBuf, std::fs::FileType)>> {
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
    Ok(found)
}

pub async fn observed(docker: &Docker, scope: Scope, home: &Path, bound: NonZero<usize>) -> Result<Observed, DriverError> {
    let filtered = |filter: String| Some(HashMap::from([("label".to_owned(), vec![filter])]));
    let mut containers = BTreeMap::new();
    for filter in listed() {
        let listing = docker.list_containers(Some(ListContainersOptions { all: true, filters: filtered(filter), ..ListContainersOptions::default() })).await?;
        containers.extend(listing.into_iter().filter_map(|container| Some((container.id.clone()?, container))));
    }
    let networks = docker.list_networks(Some(ListNetworksOptions { filters: filtered(Label::Session.to_string()) })).await?;
    let volumes = docker.list_volumes(Some(ListVolumesOptions { filters: filtered(Label::Session.to_string()) })).await?;
    let mut deadlines = BTreeMap::new();
    for (id, file, _) in entries(&kept(scope, home, Own::In(Subfolder::Deadlines))).await?.into_iter().filter(|(_, _, kind)| kind.is_file()) {
        deadlines.extend(deadline::held(&file).await?.map(|record| (id, record)));
    }
    let sockets = entries(&kept(scope, home, Own::In(Subfolder::Session))).await?.into_iter().filter_map(|(name, path, _)| Some((name.strip_suffix(".sock")?.to_owned(), path)));
    let answered = stream::iter(sockets)
        .map(async |(version, path)| {
            #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "A socket that refuses a connect or gives no answer within one second is a dead session's"))]
            let answered = matches!(tokio::time::timeout(Duration::from_secs(1), UnixStream::connect(path)).await, Ok(Ok(_)));
            answered.then_some(version)
        })
        .buffer_unordered(bound.get())
        .filter_map(ready)
        .collect()
        .await;
    Ok(Observed { containers: containers.into_values().collect(), networks, volumes: volumes.volumes.unwrap_or_default(), deadlines, answered })
}

pub async fn held(os: Os, scope: Scope, home: &Path) -> io::Result<Held> {
    let copies = entries(&kept(scope, home, Own::In(Subfolder::Engine))).await?.into_iter().filter(|(_, _, kind)| kind.is_dir());
    let copies = copies.map(|(version, _, _)| (version.clone(), kept(scope, home, Own::Engine { version: &version }))).collect();
    let mut jobs = BTreeMap::new();
    for folder in [folder(os, scope, home), kept(scope, home, Own::In(Subfolder::Daemons))] {
        for (_, path, _) in entries(&folder).await?.into_iter().filter(|(name, _, kind)| kind.is_file() && name.starts_with(OWN)) {
            jobs.insert(path.clone(), fs_err::tokio::read(path).await?);
        }
    }
    let mut logs = BTreeMap::new();
    for (name, path, _) in entries(&kept(scope, home, Own::In(Subfolder::Logs))).await?.into_iter().filter(|(_, _, kind)| kind.is_file()) {
        logs.insert(name, fs_err::tokio::metadata(path).await?.len());
    }
    Ok(Held { copies, jobs, logs })
}

pub async fn cleared(docker: &Docker, scope: Scope, home: &Path, sweep: Sweep, bound: NonZero<usize>) -> Result<(), NEVec<DriverError>> {
    let Sweep { containers, networks, volumes, deadlines } = sweep;
    let forced = Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
    each(containers, bound, async |id| Ok(gone(docker.remove_container(&id, forced.clone()).await).map(drop)?)).await?;
    each(networks, bound, async |id| Ok(gone(docker.remove_network(&id).await).map(drop)?)).await?;
    each(volumes, bound, async |name| Ok(gone(docker.remove_volume(&name, None::<RemoveVolumeOptions>).await).map(drop)?)).await?;
    each(deadlines, bound, async |id| removed(&kept(scope, home, Own::Deadline { id: &id })).await).await
}

pub async fn tidied(scope: Scope, home: &Path, trim: Trim, bound: NonZero<usize>) -> Result<(), NEVec<DriverError>> {
    let Trim { copies, rotated, removed: files } = trim;
    let unnamed = each(copies, bound, async |version| match fs_err::tokio::remove_dir_all(kept(scope, home, Own::In(Subfolder::Engine)).join(version)).await {
        Err(gone) if gone.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => Ok(removed?),
    });
    let rotations = each(rotated, bound, async |name| {
        let log = kept(scope, home, Own::Log { name: &name });
        for number in (1..ROTATED).rev() {
            match fs_err::tokio::rename(log.with_added_extension(number.to_string()), log.with_added_extension((number + 1).to_string())).await {
                Err(gone) if gone.kind() == io::ErrorKind::NotFound => (),
                renamed => renamed?,
            }
        }
        let truncated = task::spawn_blocking(move || {
            let mut live = fs_err::OpenOptions::new().read(true).write(true).open(&log)?;
            io::copy(&mut live, &mut fs_err::File::create(log.with_added_extension("1"))?)?;
            live.set_len(0)
        });
        Ok(truncated.await.map_err(io::Error::from)??)
    });
    let logs = each(files, bound, async |file| removed(&kept(scope, home, Own::In(Subfolder::Logs)).join(file)).await);
    let failed = <[_; 3]>::from(future::join3(unnamed, rotations, logs).await).into_iter().filter_map(Result::err).flatten().collect::<Vec<_>>();
    NEVec::try_from_vec(failed).map_or(Ok(()), Err)
}

async fn each(items: BTreeSet<String>, bound: NonZero<usize>, removal: impl AsyncFn(String) -> Result<(), DriverError>) -> Result<(), NEVec<DriverError>> {
    let failed = stream::iter(items).map(|item| removal(item)).buffer_unordered(bound.get()).filter_map(async |outcome| outcome.err()).collect().await;
    NEVec::try_from_vec(failed).map_or(Ok(()), Err)
}

async fn removed(file: &Path) -> Result<(), DriverError> {
    match fs_err::tokio::remove_file(file).await {
        Err(gone) if gone.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => Ok(removed?),
    }
}
