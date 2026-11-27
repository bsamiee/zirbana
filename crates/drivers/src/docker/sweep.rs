use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{FileType, Permissions};
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use bollard::models::ContainerSummary;
use bollard::query_parameters::{ListContainersOptions, ListNetworksOptions, RemoveVolumeOptions, StatsOptions};
use futures::{StreamExt as _, TryStreamExt as _, future, stream};
use itertools::Itertools as _;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use tokio::net::UnixStream;
use tokio::time::error::Elapsed;
use tokio::{task, time};
use validated::Validated;
use zirbana_planner::docker::Label;
use zirbana_planner::docker::deadline::{Record, renewal};
use zirbana_planner::folder::{Own, Subfolder, kept};
use zirbana_planner::tend::{Observed, Sweep, listed};
use zirbana_store::written;
use zirbana_types::{Scope, read};

use super::{Docker, discarded, filters, gone, identified, listed_volumes};
use crate::DriverError;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn held(file: &Path) -> Result<Option<Record>, DriverError> {
    match fs_err::tokio::read(file).await {
        Ok(bytes) => read::<Record>(&bytes).map(Some).map_err(|source| DriverError::Unread { file: file.to_owned(), source }),
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(source.into()),
    }
}

pub async fn renewed(docker: &Docker, file: &Path, container: &ContainerSummary, now: Timestamp) -> Result<Option<Record>, NEVec<DriverError>> {
    let id = identified(container)?;
    let sampled = async { gone(docker.stats(id, Some(StatsOptions { stream: false, one_shot: true })).try_next().await) };
    let (sampled, record) = future::join(sampled, held(file)).await;
    let (polled, record) = Validated::from(sampled).map2(Validated::from(record), |answer, kept| (answer, kept)).ok()?;
    let Some(sample) = polled else { return Ok(None) };
    let stats = sample.ok_or_else(|| DriverError::Unanswered { subject: id.to_owned() })?;
    let Some(next) = renewal(record.as_ref(), container, &stats, now).map_err(DriverError::from)? else { return Ok(None) };
    #[expect(clippy::expect_used, reason = "`Record` holds a `Timestamp`, which serializes through `collect_str`, and a `u64`, and `serde_json` writes either into a `Vec<u8>` for every value")]
    let bytes = serde_json::to_vec(&next).expect("a record of plain fields");
    let path = file.to_owned();
    let wrote = task::spawn_blocking(move || written(&path, Permissions::from_mode(0o600), bytes.as_slice())).await;
    wrote.map_err(io::Error::from).flatten().map_err(DriverError::from)?;
    Ok(Some(next))
}

pub async fn observed(docker: &Docker, scope: Scope, home: &Path, bound: NonZero<usize>) -> Result<(Observed, Vec<DriverError>), NEVec<DriverError>> {
    let entries = async |folder: PathBuf| {
        let listing = task::spawn_blocking(move || match fs_err::read_dir(&folder) {
            Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            opened => opened?.map(|next| next.and_then(|item| Ok((item.path(), item.file_type()?)))).collect::<io::Result<Vec<(PathBuf, FileType)>>>(),
        });
        Ok::<_, DriverError>(listing.await.map_err(io::Error::from)??)
    };
    let containers = async {
        let listings = future::join_all(
            listed().map(|filter| docker.list_containers(Some(ListContainersOptions { all: true, filters: Some(filters("label", vec![filter])), ..ListContainersOptions::default() }))),
        );
        Ok::<_, DriverError>(
            listings
                .await
                .into_iter()
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .flatten()
                .map(|container| (container.id.clone(), container))
                .collect::<BTreeMap<_, _>>()
                .into_values()
                .collect::<Vec<_>>(),
        )
    };
    let networks = docker.list_networks(Some(ListNetworksOptions { filters: Some(filters("label", vec![Label::Session.to_string()])) }));
    let volumes = listed_volumes(docker, filters("label", vec![Label::Session.to_string()]));
    let deadlines = async {
        let found = entries(kept(scope, home, Own::In(Subfolder::Deadlines))).await?;
        let regular = found.into_iter().filter(|(file, kind)| kind.is_file() && file.file_name().is_some_and(|name| !name.as_bytes().starts_with(b".")));
        let ids = regular.filter_map(|(file, _)| Some((file.file_name()?.to_str()?.to_owned(), file)));
        let outcomes = stream::iter(ids).map(async |(id, file)| Ok::<_, DriverError>(held(&file).await?.map(|record| (id, record)))).buffer_unordered(bound.get()).collect::<Vec<_>>().await;
        let (records, unread): (Vec<_>, Vec<_>) = outcomes.into_iter().partition_result();
        Ok::<_, DriverError>((records.into_iter().flatten().collect::<BTreeMap<_, _>>(), unread))
    };
    let answered = async {
        let found = entries(kept(scope, home, Own::In(Subfolder::Session))).await?;
        let sockets = found.into_iter().filter_map(|(socket, _)| {
            let version = socket.file_stem()?.to_str()?.to_owned();
            (kept(scope, home, Own::Session { version: &version }) == socket).then_some((version, socket))
        });
        #[cfg_attr(dylint_lib = "rasm_lints", expect(discarded_error, reason = "A session socket that accepts no connection within a second serves no live session"))]
        let probes = stream::iter(sockets).map(async |(version, socket)| match time::timeout(Duration::from_secs(1), UnixStream::connect(&socket)).await {
            Ok(Ok(_)) => Ok(Some(version)),
            Ok(Err(refused)) if matches!(refused.kind(), io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound) => Ok(None),
            Err(Elapsed { .. }) => Ok(None),
            Ok(Err(source)) => Err(DriverError::Unreached { socket, source }),
        });
        probes.buffer_unordered(bound.get()).try_filter_map(async |version| Ok(version)).try_collect::<BTreeSet<_>>().await
    };
    let (containers, networks, volumes, deadlines, answered) = future::join5(containers, networks, volumes, deadlines, answered).await;
    let read = Validated::from(deadlines).map2(Validated::from(answered), |(records, unread), live| (records, unread, live));
    let networks = Validated::from(networks.map_err(DriverError::from));
    let observed = Validated::from(containers).map4(networks, Validated::from(volumes), read, |containers, networks, volumes, (records, unread, live)| {
        (Observed { containers, networks, volumes, deadlines: records, answered: live }, unread)
    });
    observed.ok()
}

pub async fn cleared(docker: &Docker, scope: Scope, home: &Path, sweep: Sweep, bound: NonZero<usize>) -> Result<(), NEVec<DriverError>> {
    let Sweep { containers, networks, volumes, deadlines } = sweep;
    let removals = emptied(docker, containers.into_iter().map(Ok), networks.into_iter().map(Ok), volumes.into_iter().map(Ok), bound).await;
    let files = each(deadlines.into_iter().map(Ok), bound, async |id| match fs_err::tokio::remove_file(kept(scope, home, Own::Deadline { id: &id })).await {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(()),
        removal => Ok(removal?),
    })
    .await;
    removals.map2(files, |(), ()| ()).ok()
}

pub async fn removed(docker: &Docker, label: &str, bound: NonZero<usize>) -> Result<(), NEVec<DriverError>> {
    let owned = || filters("label", vec![format!("{}={label}", Label::Session), format!("{}={}", Label::Engine, env!("CARGO_PKG_VERSION"))]);
    let containers = docker.list_containers(Some(ListContainersOptions { all: true, filters: Some(owned()), ..ListContainersOptions::default() }));
    let networks = docker.list_networks(Some(ListNetworksOptions { filters: Some(owned()) }));
    let volumes = listed_volumes(docker, owned());
    let (containers, networks, volumes) = future::join3(containers, networks, volumes).await;
    let containers = iter::once(containers).flatten_ok().map(|answer| identified(&answer?).map(str::to_owned));
    let networks = iter::once(networks).flatten_ok().map(|answer| {
        let network = answer?;
        network.id.or(network.name).ok_or_else(|| DriverError::Unanswered { subject: label.to_owned() })
    });
    let volumes = iter::once(volumes).flatten_ok().map(|answer| answer.map(|volume| volume.name));
    emptied(docker, containers, networks, volumes, bound).await.ok()
}

async fn emptied(
    docker: &Docker,
    containers: impl IntoIterator<Item = Result<String, DriverError>>,
    networks: impl IntoIterator<Item = Result<String, DriverError>>,
    volumes: impl IntoIterator<Item = Result<String, DriverError>>,
    bound: NonZero<usize>,
) -> Validated<(), DriverError> {
    let containers = each(containers, bound, async |id| discarded(docker, &id).await).await;
    let networks = each(networks, bound, async |id| gone(docker.remove_network(&id).await).map(drop)).await;
    let volumes = each(volumes, bound, async |name| gone(docker.remove_volume(&name, None::<RemoveVolumeOptions>).await).map(drop)).await;
    containers.map3(networks, volumes, |(), (), ()| ())
}

async fn each(items: impl IntoIterator<Item = Result<String, DriverError>>, bound: NonZero<usize>, removal: impl AsyncFn(String) -> Result<(), DriverError>) -> Validated<(), DriverError> {
    let outcomes = stream::iter(items).map(async |item| removal(item?).await).buffer_unordered(bound.get()).collect::<Vec<_>>().await;
    outcomes.into_iter().collect()
}
