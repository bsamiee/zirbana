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

use bollard::errors::Error;
use bollard::query_parameters::{ListContainersOptions, ListNetworksOptions, ListVolumesOptions, RemoveContainerOptions, RemoveVolumeOptions};
use futures::{StreamExt as _, stream};
use nonempty_collections::NEVec;
use tokio::net::UnixStream;
use zirbana_document::Scope;
use zirbana_planner::deadline::Record;
use zirbana_planner::docker::SESSION;
use zirbana_planner::supervisor::{Own, folder, kept};
use zirbana_planner::tend::{Observed, Sweep, listed};
use zirbana_resolver::Os;

use crate::docker::{Docker, DriverError};

/// What a sweep fails at: Docker, or a file of the engine's folder or of its host's supervisor, which `fs_err` names.
#[derive(Debug, thiserror::Error)]
pub enum SweepError {
    #[error(transparent)]
    Docker(#[from] DriverError),
    #[error(transparent)]
    File(#[from] io::Error),
}

impl From<Error> for SweepError {
    fn from(value: Error) -> Self { Self::Docker(value.into()) }
}

impl From<SweepError> for NEVec<SweepError> {
    fn from(value: SweepError) -> Self { Self::new(value) }
}

/// What a sweep reads of this computer under a home, with at most `bound` sockets tried at once.
///
/// Docker is listed by the planner's label filters, one listing after another, and a container two filters list is one. Each file of `deadlines`
/// is a deadline record by its container's name, each socket of `session` answers where a connect ends within one second, each folder of `engine`
/// is a copy by its version, and a job names a version where a file of the user's supervisor folder named under `zirbana.` holds that copy's path.
pub async fn observed(docker: &Docker, os: Os, home: &Path, bound: NonZero<usize>) -> Result<Observed, SweepError> {
    let filtered = |filter: String| Some(HashMap::from([("label".to_owned(), vec![filter])]));
    let mut containers = BTreeMap::new();
    for filter in listed() {
        let listing = docker.list_containers(Some(ListContainersOptions { all: true, filters: filtered(filter), ..ListContainersOptions::default() })).await?;
        containers.extend(listing.into_iter().filter_map(|container| Some((container.id.clone()?, container))));
    }
    let networks = docker.list_networks(Some(ListNetworksOptions { filters: filtered(SESSION.to_owned()) })).await?;
    let volumes = docker.list_volumes(Some(ListVolumesOptions { filters: filtered(SESSION.to_owned()) })).await?;
    // Each entry of a folder by its name, none where the folder does not exist.
    let entries = async |place: &Path| {
        let mut read = match fs_err::tokio::read_dir(place).await {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            read => read?,
        };
        let mut found = Vec::new();
        while let Some(entry) = read.next_entry().await? {
            if let Some(name) = entry.file_name().to_str() {
                found.push((name.to_owned(), entry.path()));
            }
        }
        io::Result::Ok(found)
    };
    let place = kept(Scope::User, home, Own::Folder);
    let mut deadlines = BTreeMap::new();
    for (name, file) in entries(&place.join("deadlines")).await? {
        let bytes = fs_err::tokio::read(&file).await?;
        // A record's failure names its field, and text after the record is refused.
        let decoded = || -> io::Result<Record> {
            let mut json = serde_json::Deserializer::from_slice(&bytes);
            let record = serde_path_to_error::deserialize(&mut json).map_err(|source| io::Error::new(io::ErrorKind::InvalidData, source))?;
            json.end()?;
            Ok(record)
        };
        deadlines.insert(name, decoded().map_err(|source| DriverError::Record { file, source })?);
    }
    let sockets = entries(&place.join("session")).await?.into_iter().filter_map(|(name, path)| Some((name.strip_suffix(".sock")?.to_owned(), path)));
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
    let copies = entries(&place.join("engine")).await?.into_iter().map(|(version, _)| version).collect::<BTreeSet<_>>();
    let mut jobs = Vec::new();
    for (_, path) in entries(&folder(os, Scope::User, home)).await?.into_iter().filter(|(name, _)| name.starts_with("zirbana.")) {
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
pub async fn cleared(docker: &Docker, home: &Path, sweep: Sweep, bound: NonZero<usize>) -> Result<(), NEVec<SweepError>> {
    async fn each(items: BTreeSet<String>, bound: NonZero<usize>, removal: impl AsyncFn(String) -> Result<(), SweepError>) -> Result<(), NEVec<SweepError>> {
        let failed = stream::iter(items).map(|item| removal(item)).buffer_unordered(bound.get()).filter_map(async |outcome| outcome.err()).collect().await;
        NEVec::try_from_vec(failed).map_or(Ok(()), Err)
    }
    let Sweep { containers, networks, volumes, copies } = sweep;
    let gone = |removal: Result<(), Error>| match removal {
        Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
        removal => removal.map_err(SweepError::from),
    };
    let forced = Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() });
    each(containers, bound, async |id| gone(docker.remove_container(&id, forced.clone()).await)).await?;
    each(networks, bound, async |id| gone(docker.remove_network(&id).await)).await?;
    each(volumes, bound, async |name| gone(docker.remove_volume(&name, None::<RemoveVolumeOptions>).await)).await?;
    let engine = kept(Scope::User, home, Own::Folder).join("engine");
    each(copies, bound, async |version| Ok(fs_err::tokio::remove_dir_all(engine.join(version)).await?)).await
}
