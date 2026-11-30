use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{FileType, TryLockError};
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use bollard::models::ContainerSummary;
use bollard::query_parameters::{ListContainersOptions, ListNetworksOptions, RemoveVolumeOptions, StatsOptions};
use bollard_stubs::models::{Network, Volume};
use futures::{StreamExt as _, TryStreamExt as _, future, stream};
use itertools::Itertools as _;
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::NEVec;
use serde::Deserialize as _;
use serde::de::value;
use serde::de::value::StrDeserializer;
use tokio::task;
use validated::Validated;
use zirbana_document::{Duration, LifetimeDiscriminants, Refusal, Renew, read};
use zirbana_plan::{EngineHome, HOUSEKEEPING_MINUTES, Own, Subfolder, kept};

use crate::DockerError;
use crate::convergence::{discarded, filters, gone, identified, listed_volumes};
use crate::deadline::{Record, due, renewal};
use crate::download::staged;
use crate::endpoint::Docker;
use crate::project::{HELPER, Label, labelled};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct SweepObservation {
    pub containers: Vec<ContainerSummary>,
    pub networks: Vec<Network>,
    pub volumes: Vec<Volume>,
    pub deadlines: BTreeMap<String, Record>,
    pub answered: BTreeSet<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Sweep {
    pub containers: BTreeSet<String>,
    pub networks: BTreeSet<String>,
    pub volumes: BTreeSet<String>,
    pub deadlines: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn held(file: &Path) -> Result<Option<Record>, DockerError> {
    match fs_err::tokio::read(file).await {
        Ok(bytes) => read::<Record>(&bytes).map(Some).map_err(|source| DockerError::Unread { file: file.to_owned(), source }),
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(source.into()),
    }
}

pub async fn renewed(docker: &Docker, file: &Path, container: &ContainerSummary, now: Timestamp) -> Result<Option<Record>, NEVec<DockerError>> {
    let id = identified(container)?;
    let sampled = async { gone(docker.stats(id, Some(StatsOptions { stream: false, one_shot: true })).try_next().await) };
    let (sampled, record) = future::join(sampled, held(file)).await;
    let (polled, record) = Validated::from(sampled).map2(Validated::from(record), |answer, kept| (answer, kept)).ok()?;
    let Some(sample) = polled else { return Ok(None) };
    let stats = sample.ok_or_else(|| DockerError::Unanswered { subject: id.to_owned() })?;
    let Some(next) = renewal(record.as_ref(), container, &stats, now)? else { return Ok(None) };
    #[expect(clippy::expect_used, reason = "`Record` holds a `Timestamp`, which serializes through `collect_str`, and a `u64`, and `serde_json` writes either into a `Vec<u8>` for every value")]
    let bytes = serde_json::to_vec(&next).expect("a record of plain fields");
    let path = file.to_owned();
    let wrote = task::spawn_blocking(move || staged(&path, 0o600, bytes.as_slice())).await;
    wrote.map_err(io::Error::from).flatten().map_err(DockerError::from)?;
    Ok(Some(next))
}

pub async fn observe_expiry(docker: &Docker, home: EngineHome<'_>, bound: NonZero<usize>) -> Result<(SweepObservation, Vec<DockerError>), NEVec<DockerError>> {
    fn taken(lock: &Path) -> Result<bool, DockerError> {
        let file = match fs_err::File::open(lock) {
            Err(absent) if absent.kind() == io::ErrorKind::NotFound => return Ok(false),
            opened => opened?,
        };
        match file.try_lock_shared() {
            Ok(()) => Ok(false),
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(source)) => Err(source.into()),
        }
    }
    let entries = async |folder: PathBuf| {
        let listing = task::spawn_blocking(move || match fs_err::read_dir(&folder) {
            Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            opened => opened?.map(|next| next.and_then(|item| Ok((item.path(), item.file_type()?)))).collect::<io::Result<Vec<(PathBuf, FileType)>>>(),
        });
        Ok::<_, DockerError>(listing.await.map_err(io::Error::from)??)
    };
    let containers = async {
        let listings = future::join_all(
            expiring_labels().map(|filter| docker.list_containers(Some(ListContainersOptions { all: true, filters: Some(filters("label", vec![filter])), ..ListContainersOptions::default() }))),
        );
        Ok::<_, DockerError>(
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
        let found = entries(kept(home, Own::In(Subfolder::Deadlines))).await?;
        let regular = found.into_iter().filter(|(file, kind)| kind.is_file() && file.file_name().is_some_and(|name| !name.as_bytes().starts_with(b".")));
        let ids = regular.filter_map(|(file, _)| Some((file.file_name()?.to_str()?.to_owned(), file)));
        let outcomes = stream::iter(ids).map(async |(id, file)| Ok::<_, DockerError>(held(&file).await?.map(|record| (id, record)))).buffer_unordered(bound.get()).collect::<Vec<_>>().await;
        let (records, unread): (Vec<_>, Vec<_>) = outcomes.into_iter().partition_result();
        Ok::<_, DockerError>((records.into_iter().flatten().collect::<BTreeMap<_, _>>(), unread))
    };
    let answered = async {
        let found = entries(kept(home, Own::In(Subfolder::Session))).await?;
        let sessions = found.into_iter().filter_map(|(socket, _)| {
            let version = socket.file_stem()?.to_str()?.to_owned();
            let locks = [Own::SocketLock { version: &version }, Own::SessionLock { version: &version }].map(|own| kept(home, own));
            (kept(home, Own::Socket { version: &version }) == socket).then_some((version, locks))
        });
        let sessions = sessions.collect::<Vec<_>>();
        let read = task::spawn_blocking(move || {
            let occupied = |locks: [PathBuf; 2]| locks.iter().map(PathBuf::as_path).map(taken).process_results(|mut each| each.any(|locked| locked));
            let live = sessions.into_iter().map(|(version, locks)| occupied(locks).map(|locked| locked.then_some(version)));
            live.process_results(|versions| versions.flatten().collect::<BTreeSet<_>>())
        });
        read.await.map_err(io::Error::from).map_err(DockerError::from)?
    };
    let (containers, networks, volumes, deadlines, answered) = future::join5(containers, networks, volumes, deadlines, answered).await;
    let read = Validated::from(deadlines).map2(Validated::from(answered), |(records, unread), live| (records, unread, live));
    let networks = Validated::from(networks.map_err(DockerError::from));
    let observed = Validated::from(containers).map4(networks, Validated::from(volumes), read, |containers, networks, volumes, (records, unread, live)| {
        (SweepObservation { containers, networks, volumes, deadlines: records, answered: live }, unread)
    });
    observed.ok()
}

pub async fn cleared(docker: &Docker, home: EngineHome<'_>, sweep: Sweep, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
    let Sweep { containers, networks, volumes, deadlines } = sweep;
    let removals = emptied(docker, containers.into_iter().map(Ok), networks.into_iter().map(Ok), volumes.into_iter().map(Ok), bound).await;
    let files = each(deadlines.into_iter().map(Ok), bound, async |id| match fs_err::tokio::remove_file(kept(home, Own::Deadline { id: &id })).await {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(()),
        removal => Ok(removal?),
    })
    .await;
    removals.map2(files, |(), ()| ()).ok()
}

pub async fn removed(docker: &Docker, label: &str, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
    let owned = || filters("label", vec![format!("{}={label}", Label::Session), format!("{}={}", Label::Engine, env!("CARGO_PKG_VERSION"))]);
    let containers = docker.list_containers(Some(ListContainersOptions { all: true, filters: Some(owned()), ..ListContainersOptions::default() }));
    let networks = docker.list_networks(Some(ListNetworksOptions { filters: Some(owned()) }));
    let volumes = listed_volumes(docker, owned());
    let (containers, networks, volumes) = future::join3(containers, networks, volumes).await;
    let containers = iter::once(containers).flatten_ok().map(|answer| identified(&answer?).map(str::to_owned));
    let networks = iter::once(networks).flatten_ok().map(|answer| {
        let network = answer?;
        network.id.or(network.name).ok_or_else(|| DockerError::Unanswered { subject: label.to_owned() })
    });
    let volumes = iter::once(volumes).flatten_ok().map(|answer| answer.map(|volume| volume.name));
    emptied(docker, containers, networks, volumes, bound).await.ok()
}

async fn emptied(
    docker: &Docker,
    containers: impl IntoIterator<Item = Result<String, DockerError>>,
    networks: impl IntoIterator<Item = Result<String, DockerError>>,
    volumes: impl IntoIterator<Item = Result<String, DockerError>>,
    bound: NonZero<usize>,
) -> Validated<(), DockerError> {
    let containers = each(containers, bound, async |id| discarded(docker, &id).await).await;
    let networks = each(networks, bound, async |id| gone(docker.remove_network(&id).await).map(drop)).await;
    let volumes = each(volumes, bound, async |name| gone(docker.remove_volume(&name, None::<RemoveVolumeOptions>).await).map(drop)).await;
    containers.map3(networks, volumes, |(), (), ()| ())
}

async fn each(items: impl IntoIterator<Item = Result<String, DockerError>>, bound: NonZero<usize>, removal: impl AsyncFn(String) -> Result<(), DockerError>) -> Validated<(), DockerError> {
    let outcomes = stream::iter(items).map(async |item| removal(item?).await).buffer_unordered(bound.get()).collect::<Vec<_>>().await;
    outcomes.into_iter().collect()
}

#[must_use]
pub fn expiring_labels() -> [String; 3] { [format!("{}={}", Label::Lifetime, LifetimeDiscriminants::Expiring), Label::Session.to_string(), format!("{}={HELPER}", Label::Project)] }

pub fn renewing(containers: &[ContainerSummary]) -> impl Iterator<Item = (&ContainerSummary, &str)> {
    containers.iter().filter_map(|container| {
        let labels = container.labels.as_ref();
        let renew = Renew::deserialize(StrDeserializer::<value::Error>::new(labelled(labels, Label::Renew)?));
        match (container.id.as_deref(), ending(labels), renew, labelled(labels, Label::Time)) {
            (Some(id), Some(LifetimeDiscriminants::Expiring), Ok(Renew::Activity), Some(_)) => Some((container, id)),
            (None, _, Ok(Renew::Activity), _)
            | (_, None | Some(LifetimeDiscriminants::Ephemeral | LifetimeDiscriminants::Stable), Ok(Renew::Activity), _)
            | (_, Some(LifetimeDiscriminants::Expiring), Ok(Renew::Activity), None)
            | (_, _, Err(value::Error { .. }), _) => None,
        }
    })
}

#[must_use]
pub fn swept(observed: &SweepObservation, now: Timestamp) -> Sweep {
    let SweepObservation { containers, networks, volumes, deadlines, answered } = observed;
    let dead = |labels| labelled(labels, Label::Session).is_some() && labelled(labels, Label::Engine).is_some_and(|engine| !answered.contains(engine));
    let previous = now.as_second().saturating_sub(SignedDuration::from_mins(HOUSEKEEPING_MINUTES.into()).as_secs());
    let judged = containers.iter().filter_map(|container| {
        let (id, labels) = (container.id.as_deref()?, container.labels.as_ref());
        let expiring = matches!(ending(labels), Some(LifetimeDiscriminants::Expiring));
        let expired = expiring && due(deadlines.get(id), labels).is_none_or(|instant| instant < now);
        let lasts = match labelled(labels, Label::Time).map(str::parse::<Duration>) {
            Some(Ok(time)) => time.as_ref().as_secs(),
            Some(Err(
                Refusal::Value { rule: _, found: _ }
                | Refusal::Duplicate { subject: _, by: _ }
                | Refusal::Unresolved { subject: _, names: _, within: _ }
                | Refusal::Unhonored { subject: _, field: _, by: _, within: _ }
                | Refusal::Cycle { daemon: _, within: _ },
            ))
            | None => 0,
        };
        let helper = labelled(labels, Label::Project) == Some(HELPER);
        let stale = helper && container.created.is_some_and(|created| created.saturating_add(lasts) < previous);
        Some((id, expiring, expired || stale || dead(labels)))
    });
    let (removed, staying): (Vec<_>, Vec<_>) = judged.partition(|(_, _, gone)| *gone);
    let holding = staying.into_iter().filter_map(|(id, expiring, _)| expiring.then_some(id)).collect::<BTreeSet<_>>();
    Sweep {
        containers: removed.into_iter().map(|(id, _, _)| id.to_owned()).collect(),
        networks: networks.iter().filter(|network| dead(network.labels.as_ref())).filter_map(|network| network.id.clone()).collect(),
        volumes: volumes.iter().filter(|volume| dead(Some(&volume.labels))).map(|volume| volume.name.clone()).collect(),
        deadlines: deadlines.keys().filter(|id| !holding.contains(id.as_str())).cloned().collect(),
    }
}

fn ending(labels: Option<&HashMap<String, String>>) -> Option<LifetimeDiscriminants> {
    match labelled(labels, Label::Lifetime).map(|text| LifetimeDiscriminants::deserialize(StrDeserializer::<value::Error>::new(text))) {
        Some(Ok(ending)) => Some(ending),
        Some(Err(value::Error { .. })) | None => None,
    }
}
