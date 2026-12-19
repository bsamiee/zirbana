use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{FileType, TryLockError};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};

use bollard::models::{ContainerSummary, ContainerSummaryStateEnum};
use bollard::query_parameters::{ListContainersOptions, ListNetworksOptions, RemoveVolumeOptions};
use bollard_stubs::models::{Network, Volume};
use futures::{StreamExt, future, stream};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::NEVec;
use serde::Deserialize;
use serde::de::value;
use serde::de::value::StrDeserializer;
use tokio::task;
use validated::Validated;
use zirbana_document::{LifetimeDiscriminants, Renew};
use zirbana_plan::{EngineHome, HOUSEKEEPING_MINUTES, Own, Subfolder, kept};

use crate::DockerError;
use crate::convergence::{filters, gone, identified, listed_volumes, retired};
use crate::deadline::{Record, due, held};
use crate::endpoint::Docker;
use crate::networking::attached;
use crate::project::{HELPER, Label, SessionHome, labelled};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct SweepObservation {
    pub containers: Vec<ContainerSummary>,
    pub networks: Vec<Network>,
    pub volumes: Vec<Volume>,
    pub deadlines: BTreeMap<String, Record>,
    pub unread_deadlines: BTreeSet<String>,
    pub answered: BTreeSet<String>,
    pub home: Option<SessionHome>,
    pub sockets: BTreeSet<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Sweep {
    pub containers: BTreeSet<String>,
    pub deadlines: BTreeSet<String>,
    pub sessions: BTreeMap<String, SessionObjects>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SessionObjects {
    pub containers: BTreeSet<String>,
    pub networks: BTreeSet<String>,
    pub volumes: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn observe_expiry(docker: &Docker, home: EngineHome<'_>, bound: NonZero<usize>) -> Result<(SweepObservation, Vec<DockerError>), NEVec<DockerError>> {
    fn taken(lock: &Path) -> Result<bool, DockerError> {
        match fs_err::File::open(lock) {
            Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(false),
            opened => match opened?.try_lock_shared() {
                Ok(()) => Ok(false),
                Err(TryLockError::WouldBlock) => Ok(true),
                Err(TryLockError::Error(source)) => Err(source.into()),
            },
        }
    }
    let entries = async |folder: PathBuf| {
        let listing = task::spawn_blocking(move || {
            let opened = match fs_err::read_dir(folder) {
                Err(absent) if absent.kind() == io::ErrorKind::NotFound => None,
                opened => Some(opened?),
            };
            opened
                .into_iter()
                .flatten()
                .map(|next| {
                    let item = next?;
                    Ok((item.path(), item.file_type()?))
                })
                .collect::<io::Result<Vec<(PathBuf, FileType)>>>()
        });
        Ok::<_, DockerError>(listing.await.map_err(io::Error::from)??)
    };
    let owner = SessionHome::new(home)?;
    let scope = || format!("{}={}", Label::Home, owner.as_str());
    let ours = |labels: Option<&HashMap<String, String>>| labelled(labels, Label::Home) == Some(owner.as_str());
    let containers = async {
        let listings = future::join_all(
            expiring_labels()
                .into_iter()
                .chain([scope()])
                .map(|filter| docker.list_containers(Some(ListContainersOptions { all: true, filters: Some(filters("label", vec![filter])), ..ListContainersOptions::default() }))),
        );
        Ok::<_, DockerError>(
            listings
                .await
                .into_iter()
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .flatten()
                .filter(|container| labelled(container.labels.as_ref(), Label::Session).is_none() || ours(container.labels.as_ref()))
                .map(|container| (container.id.clone(), container))
                .collect::<BTreeMap<_, _>>()
                .into_values()
                .collect::<Vec<_>>(),
        )
    };
    let networks = docker.list_networks(Some(ListNetworksOptions { filters: Some(filters("label", vec![scope()])) }));
    let volumes = listed_volumes(docker, filters("label", vec![scope()]));
    let deadlines = async {
        let found = entries(kept(home, Own::In(Subfolder::Deadlines))).await?;
        let regular = found.into_iter().filter(|(file, kind)| kind.is_file() && file.file_name().is_some_and(|name| !name.as_bytes().starts_with(b".")));
        let ids = regular.filter_map(|(file, _)| Some((file.file_name()?.to_str()?.to_owned(), file)));
        let outcomes = stream::iter(ids)
            .map(async |(id, file)| match held(&file).await {
                Ok(record) => Ok(record.map(|record| (id, record))),
                Err(error) => Err((id, error)),
            })
            .buffer_unordered(bound.get())
            .collect::<Vec<_>>()
            .await;
        let (records, unread): (Vec<_>, Vec<_>) = outcomes.into_iter().partition_result();
        let (unread_ids, errors): (BTreeSet<_>, Vec<_>) = unread.into_iter().unzip();
        Ok::<_, DockerError>((records.into_iter().flatten().collect::<BTreeMap<_, _>>(), unread_ids, errors))
    };
    let answered = async {
        let found = entries(kept(home, Own::In(Subfolder::Session))).await?;
        let sessions = found
            .iter()
            .filter_map(|(file, _)| {
                let name = file.file_name()?.to_str()?;
                [".sock.lock", ".sock", ".lock"].into_iter().find_map(|suffix| name.strip_suffix(suffix)).filter(|version| engine_version(version)).map(str::to_owned)
            })
            .collect::<BTreeSet<_>>();
        let sockets = found.iter().filter_map(|(file, kind)| {
            let version = file.file_name()?.to_str()?.strip_suffix(".sock")?;
            (kind.is_socket() && engine_version(version)).then(|| version.to_owned())
        });
        let sockets = sockets.collect::<BTreeSet<_>>();
        let sessions = sessions
            .into_iter()
            .map(|version| {
                let locks = [Own::SocketLock { version: &version }, Own::SessionLock { version: &version }].map(|own| kept(home, own));
                (version, locks)
            })
            .collect::<Vec<_>>();
        let read = task::spawn_blocking(move || {
            let live = sessions.into_iter().map(|(version, locks)| Ok::<_, DockerError>((taken(&locks[0])? || taken(&locks[1])?).then_some(version)));
            live.process_results(|versions| versions.flatten().collect::<BTreeSet<_>>())
        });
        Ok::<_, DockerError>((read.await.map_err(io::Error::from)??, sockets))
    };
    let (containers, networks, volumes, deadlines, answered) = future::join5(containers, networks, volumes, deadlines, answered).await;
    let read = Validated::from(deadlines).map2(Validated::from(answered), |(records, unread_ids, errors), live| (records, unread_ids, errors, live));
    let networks = Validated::from(networks.map_err(DockerError::from));
    let observed = Validated::from(containers).map4(networks, Validated::from(volumes), read, |containers, networks, volumes, (records, unread_ids, errors, (live, sockets))| {
        (SweepObservation { containers, networks, volumes, deadlines: records, unread_deadlines: unread_ids, answered: live, home: Some(owner), sockets }, errors)
    });
    observed.ok()
}

pub async fn cleared(docker: &Docker, home: EngineHome<'_>, sweep: Sweep, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
    let Sweep { containers, deadlines, sessions } = sweep;
    let owner = SessionHome::new(home)?;
    let session = stream::iter(sessions)
        .then(async |(version, objects)| -> Result<(), NEVec<DockerError>> {
            let locks = [Own::SocketLock { version: &version }, Own::SessionLock { version: &version }].map(|own| kept(home, own));
            let locked = task::spawn_blocking(move || -> io::Result<_> {
                locks[0].parent().map(fs_err::create_dir_all).transpose()?;
                let lock = |path: &Path| -> io::Result<Option<fs_err::File>> {
                    match fs_err::OpenOptions::new().write(true).create(true).truncate(false).open(path) {
                        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(None),
                        opened => {
                            let opened = opened?;
                            match opened.try_lock() {
                                Ok(()) => Ok(Some(opened)),
                                Err(TryLockError::WouldBlock) => Ok(None),
                                Err(TryLockError::Error(source)) => Err(source),
                            }
                        }
                    }
                };
                match lock(&locks[0])? {
                    Some(socket) => Ok(lock(&locks[1])?.map(|session| (socket, session))),
                    None => Ok(None),
                }
            })
            .await
            .map_err(io::Error::from)
            .map_err(DockerError::from)?
            .map_err(DockerError::from)?;
            match locked {
                Some(_locked) => {
                    let socket = unlink_socket(&kept(home, Own::Socket { version: &version })).await;
                    let owns_volume = |labels: &HashMap<String, String>| session_owner(Some(labels)).is_some_and(|(scope, engine, _)| owner.as_str() == scope && version.as_str() == engine);
                    let cleaned = emptied(docker, objects.containers.into_iter().map(Ok), objects.networks.into_iter().map(Ok), objects.volumes.into_iter().map(Ok), owns_volume, bound).await;
                    cleaned.map2(Validated::from(socket), |(), ()| ()).ok()
                }
                None => Ok(()),
            }
        })
        .collect::<Vec<_>>();
    let failed = stream::iter(containers)
        .map(async |id| retired(docker, &id).await.err().map(|failure| (id, failure)))
        .buffer_unordered(bound.get())
        .filter_map(async |failed| failed)
        .collect::<BTreeMap<_, _>>()
        .await;
    let files = each(deadlines.into_iter().filter(|id| !failed.contains_key(id)).map(Ok), bound, async |id| match fs_err::tokio::remove_file(kept(home, Own::Deadline { id: &id })).await {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(()),
        removal => Ok(removal?),
    })
    .await;
    let session_failures = session.await.into_iter().filter_map(Result::err).flatten().collect();
    let settled_sessions = NEVec::try_from_vec(session_failures).map_or(Validated::Good(()), Validated::Fail);
    let removals = NEVec::try_from_vec(failed.into_values().collect()).map_or(Validated::Good(()), Validated::Fail);
    removals.map3(files, settled_sessions, |(), (), ()| ()).ok()
}

pub async fn removed(docker: &Docker, home: &SessionHome, label: Option<&str>, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
    let version = env!("CARGO_PKG_VERSION");
    let owned = || filters("label", iter::chain([format!("{}={home}", Label::Home), format!("{}={version}", Label::Engine)], label.map(|label| format!("{}={label}", Label::Session))).collect());
    let scoped = |labels: Option<&HashMap<String, String>>| {
        session_owner(labels).is_some_and(|(owner, engine, actual)| home.as_str() == owner && version == engine && label.is_none_or(|asked| asked == actual))
    };
    let containers = docker.list_containers(Some(ListContainersOptions { all: true, filters: Some(owned()), ..ListContainersOptions::default() }));
    let networks = docker.list_networks(Some(ListNetworksOptions { filters: Some(owned()) }));
    let volumes = listed_volumes(docker, owned());
    let (containers, networks, volumes) = future::join3(containers, networks, volumes).await;
    let containers = iter::once(containers)
        .flatten_ok()
        .filter_map(|answer| match answer {
            Ok(held) if scoped(held.labels.as_ref()) => Some(identified(&held).map(|id| (id.to_owned(), labelled(held.labels.as_ref(), Label::Application).is_some()))),
            Ok(_) => None,
            Err(source) => Some(Err(source.into())),
        })
        .collect::<Vec<_>>();
    let applications = containers.iter().filter_map(|held| match held {
        Ok((id, true)) => Some(Ok(id.clone())),
        Ok((_, false)) | Err(_) => None,
    });
    let stopped = each(applications, bound, async |id| retired(docker, &id).await).await;
    let containers = containers.into_iter().filter_map(|held| match held {
        Ok((id, false)) => Some(Ok(id)),
        Ok((_, true)) => None,
        Err(error) => Some(Err(error)),
    });
    let networks = iter::once(networks).flatten_ok().filter_map(|answer| match answer {
        Ok(network) if scoped(network.labels.as_ref()) => Some(network.id.ok_or_else(|| DockerError::Unanswered { subject: network.name.unwrap_or_else(|| home.to_string()) })),
        Ok(_) => None,
        Err(source) => Some(Err(source.into())),
    });
    let volumes = iter::once(volumes).flatten_ok().filter_map(|answer| match answer {
        Ok(volume) if scoped(Some(&volume.labels)) => Some(Ok(volume.name)),
        Ok(_) => None,
        Err(source) => Some(Err(source)),
    });
    stopped.map2(emptied(docker, containers, networks, volumes, |labels| scoped(Some(labels)), bound).await, |(), ()| ()).ok()
}

pub async fn unlink_socket(path: &Path) -> Result<(), DockerError> {
    let removal = match fs_err::tokio::symlink_metadata(path).await {
        Ok(held) if held.file_type().is_socket() => fs_err::tokio::remove_file(path).await,
        Ok(_) => Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} is not a socket", path.display()))),
        Err(source) => Err(source),
    };
    match removal {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(()),
        removal => Ok(removal?),
    }
}

async fn emptied(
    docker: &Docker,
    containers: impl IntoIterator<Item = Result<String, DockerError>>,
    networks: impl IntoIterator<Item = Result<String, DockerError>>,
    volumes: impl IntoIterator<Item = Result<String, DockerError>>,
    owns_volume: impl Fn(&HashMap<String, String>) -> bool,
    bound: NonZero<usize>,
) -> Validated<(), DockerError> {
    let containers = each(containers, bound, async |id| retired(docker, &id).await).await;
    let networks = each(networks, bound, async |id| match attached(docker, &id).await? {
        Some(joined) if joined.is_empty() => gone(docker.remove_network(&id).await).map(drop),
        Some(_) | None => Ok(()),
    })
    .await;
    let volumes = each(volumes, bound, async |name| match gone(docker.inspect_volume(&name).await)? {
        Some(held) if owns_volume(&held.labels) => gone(docker.remove_volume(&name, None::<RemoveVolumeOptions>).await).map(drop),
        Some(_) | None => Ok(()),
    })
    .await;
    containers.map3(networks, volumes, |(), (), ()| ())
}

async fn each(items: impl IntoIterator<Item = Result<String, DockerError>>, bound: NonZero<usize>, removal: impl AsyncFn(String) -> Result<(), DockerError>) -> Validated<(), DockerError> {
    let outcomes = stream::iter(items).map(async |item| removal(item?).await).buffer_unordered(bound.get()).collect::<Vec<_>>().await;
    outcomes.into_iter().collect()
}

#[must_use]
pub fn expiring_labels() -> [String; 2] { [format!("{}={}", Label::Lifetime, LifetimeDiscriminants::Expiring), format!("{}={HELPER}", Label::Project)] }

pub fn renewing(containers: &[ContainerSummary]) -> impl Iterator<Item = (&ContainerSummary, &str)> {
    containers.iter().filter_map(|container| {
        let labels = container.labels.as_ref();
        let renew = Renew::deserialize(StrDeserializer::<value::Error>::new(labelled(labels, Label::Renew)?));
        match (container.id.as_deref(), ending(labels), renew, labelled(labels, Label::Time)) {
            (Some(id), Some(LifetimeDiscriminants::Expiring), Ok(Renew::Activity), Some(_)) => Some((container, id)),
            (None, None | Some(LifetimeDiscriminants::Ephemeral | LifetimeDiscriminants::Expiring | LifetimeDiscriminants::Stable), Ok(Renew::Activity), _)
            | (_, None | Some(LifetimeDiscriminants::Ephemeral | LifetimeDiscriminants::Stable), Ok(Renew::Activity), _)
            | (_, Some(LifetimeDiscriminants::Expiring), Ok(Renew::Activity), None)
            | (_, None | Some(LifetimeDiscriminants::Ephemeral | LifetimeDiscriminants::Expiring | LifetimeDiscriminants::Stable), Err(value::Error { .. }), _) => None,
        }
    })
}

#[must_use]
pub fn swept(observed: &SweepObservation, now: Timestamp) -> Sweep {
    let SweepObservation { containers, networks, volumes, deadlines, unread_deadlines, answered, home, sockets } = observed;
    let dead = |labels| {
        let (scope, version, _) = session_owner(labels)?;
        home.as_ref().filter(|home| home.as_str() == scope)?;
        (engine_version(version) && !answered.contains(version)).then(|| version.to_owned())
    };
    let mut sessions = sockets.iter().filter(|version| !answered.contains(*version)).map(|version| (version.clone(), SessionObjects::default())).collect::<BTreeMap<_, _>>();
    containers.iter().filter_map(|held| Some((dead(held.labels.as_ref())?, held.id.clone()?))).for_each(|(version, id)| {
        sessions.entry(version).or_default().containers.insert(id);
    });
    networks.iter().filter_map(|held| Some((dead(held.labels.as_ref())?, held.id.clone()?))).for_each(|(version, id)| {
        sessions.entry(version).or_default().networks.insert(id);
    });
    volumes.iter().filter_map(|held| Some((dead(Some(&held.labels))?, held.name.clone()))).for_each(|(version, name)| {
        sessions.entry(version).or_default().volumes.insert(name);
    });
    let previous = now.as_second().saturating_sub(SignedDuration::from_mins(HOUSEKEEPING_MINUTES.into()).as_secs());
    let judged = containers.iter().filter_map(|container| {
        let (id, labels) = (container.id.as_deref()?, container.labels.as_ref());
        let scoped = labelled(labels, Label::Session).is_none() || home.as_ref().is_some_and(|home| labelled(labels, Label::Home) == Some(home.as_str()));
        let expiring = scoped && matches!(ending(labels), Some(LifetimeDiscriminants::Expiring));
        let expired = expiring && !unread_deadlines.contains(id) && due(deadlines.get(id), labels).is_some_and(|instant| instant < now);
        let helper = labelled(labels, Label::Project) == Some(HELPER);
        let ended = matches!(container.state, Some(ContainerSummaryStateEnum::CREATED | ContainerSummaryStateEnum::STOPPED | ContainerSummaryStateEnum::EXITED | ContainerSummaryStateEnum::DEAD));
        let stale = helper && ended && container.created.is_some_and(|created| created < previous);
        Some((id, expiring, expired || stale))
    });
    let (removed, staying): (Vec<_>, Vec<_>) = judged.partition(|(_, _, gone)| *gone);
    let holding = staying.into_iter().filter_map(|(id, expiring, _)| expiring.then_some(id)).collect::<BTreeSet<_>>();
    Sweep { containers: removed.into_iter().map(|(id, _, _)| id.to_owned()).collect(), deadlines: deadlines.keys().filter(|id| !holding.contains(id.as_str())).cloned().collect(), sessions }
}

fn engine_version(version: &str) -> bool { version.starts_with(|first: char| first.is_ascii_digit()) && version.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+')) }

fn session_owner(labels: Option<&HashMap<String, String>>) -> Option<(&str, &str, &str)> { Some((labelled(labels, Label::Home)?, labelled(labels, Label::Engine)?, labelled(labels, Label::Session)?)) }

fn ending(labels: Option<&HashMap<String, String>>) -> Option<LifetimeDiscriminants> {
    match labelled(labels, Label::Lifetime).map(|text| LifetimeDiscriminants::deserialize(StrDeserializer::<value::Error>::new(text))) {
        Some(Ok(ending)) => Some(ending),
        Some(Err(value::Error { .. })) | None => None,
    }
}
