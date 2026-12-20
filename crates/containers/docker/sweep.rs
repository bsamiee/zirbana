use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{FileType, TryLockError};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};

use bollard::models::{ContainerStateStatusEnum, ContainerSummary, ContainerSummaryStateEnum, Network, Volume};
use bollard::query_parameters::{ListContainersOptions, ListNetworksOptions, RemoveVolumeOptions};
use futures::{StreamExt, future, stream};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::NEVec;
use serde::Deserialize;
use serde::de::value;
use serde::de::value::StrDeserializer;
use tokio::task;
use validated::Validated;
use zirbana_document::host::HOUSEKEEPING_MINUTES;
use zirbana_document::host::paths::{Directory, EngineHome, Location};
use zirbana_document::process::{LifetimeDiscriminants, Renew};

use crate::deadline::{Expiry, Record, due, held, stored};
use crate::endpoint::Docker;
use crate::error::DockerError;
use crate::network;
use crate::project::{HELPER, Label, Project, SessionHome, labelled};
use crate::rollout::{container_labels, filters, gone, identified, inspect_container, listed_volumes, retired};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct Observation {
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
    pub expirations: BTreeMap<String, (Expiry, Timestamp)>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SessionObjects {
    pub containers: BTreeSet<String>,
    pub networks: BTreeSet<String>,
    pub volumes: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn observe_expiry(docker: &Docker, home: EngineHome<'_>, bound: NonZero<usize>) -> Result<(Observation, Vec<DockerError>), NEVec<DockerError>> {
    fn taken(lock: &Path) -> Result<bool, DockerError> {
        match fs_err::File::open(lock) {
            Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(false),
            opened => match opened?.try_lock() {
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
        listings
            .await
            .into_iter()
            .map(|listing| listing.map_err(DockerError::from))
            .collect::<Validated<Vec<_>, _>>()
            .map(|groups| {
                groups
                    .into_iter()
                    .flatten()
                    .filter(|container| labelled(container.labels.as_ref(), Label::Session).is_none() || ours(container.labels.as_ref()))
                    .map(|container| (container.id.clone(), container))
                    .collect::<BTreeMap<_, _>>()
                    .into_values()
                    .collect::<Vec<_>>()
            })
    };
    let networks = docker.list_networks(Some(ListNetworksOptions { filters: Some(filters("label", vec![scope()])) }));
    let volumes = listed_volumes(docker, filters("label", vec![scope()]));
    let deadlines = async {
        let found = entries(home.path(Location::Directory(Directory::Deadlines))).await?;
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
        let found = match entries(home.path(Location::Directory(Directory::Session))).await {
            Ok(found) => found,
            Err(error) => return Validated::fail(error),
        };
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
                let locks = [Location::SocketLock { version: &version }, Location::SessionLock { version: &version }].map(|own| home.path(own));
                (version, locks)
            })
            .collect::<Vec<_>>();
        let read = task::spawn_blocking(move || {
            sessions
                .into_iter()
                .map(|(version, locks)| Ok::<_, DockerError>((taken(&locks[0])? || taken(&locks[1])?).then_some(version)))
                .collect::<Validated<Vec<_>, _>>()
                .map(|versions| versions.into_iter().flatten().collect::<BTreeSet<_>>())
        });
        match read.await {
            Ok(live) => live.map(|live| (live, sockets)),
            Err(source) => Validated::fail(DockerError::from(io::Error::from(source))),
        }
    };
    let (containers, networks, volumes, deadlines, answered) = future::join5(containers, networks, volumes, deadlines, answered).await;
    let read = Validated::from(deadlines).map2(answered, |(records, unread_ids, errors), live| (records, unread_ids, errors, live));
    let networks = Validated::from(networks.map_err(DockerError::from));
    let observed = containers.map4(networks, Validated::from(volumes), read, |containers, networks, volumes, (records, unread_ids, errors, (live, sockets))| {
        (Observation { containers, networks, volumes, deadlines: records, unread_deadlines: unread_ids, answered: live, home: Some(owner), sockets }, errors)
    });
    observed.ok()
}

pub async fn cleared(docker: &Docker, home: EngineHome<'_>, sweep: Sweep, now: Timestamp, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
    let Sweep { containers, deadlines, sessions, expirations } = sweep;
    let owner = SessionHome::new(home)?;
    let session = stream::iter(sessions)
        .then(async |(version, objects)| -> Result<(), NEVec<DockerError>> {
            engine_version(&version).then_some(()).ok_or_else(|| DockerError::Unanswered { subject: version.clone() })?;
            let locks = [Location::SocketLock { version: &version }, Location::SessionLock { version: &version }].map(|own| home.path(own));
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
                    let socket = unlink_socket(&home.path(Location::Socket { version: &version })).await;
                    let owns_volume = |labels: &HashMap<String, String>| session_owner(Some(labels)).is_some_and(|(scope, engine, _)| owner.as_str() == scope && version.as_str() == engine);
                    let cleaned = emptied(docker, objects.containers.into_iter().map(Ok), objects.networks.into_iter().map(Ok), objects.volumes.into_iter().map(Ok), owns_volume, bound).await;
                    cleaned.map2(Validated::from(socket), |(), ()| ()).ok()
                }
                None => Ok(()),
            }
        })
        .collect::<Vec<_>>();
    let failed = stream::iter(containers)
        .map(async |id| {
            let cleared = async {
                let Some(existing) = inspect_container(docker, &id).await? else { return Ok(()) };
                let labels = container_labels(&existing);
                let scoped = labelled(labels, Label::Session).is_none() || labelled(labels, Label::Home) == Some(owner.as_str());
                let unanswered = || DockerError::Unanswered { subject: id.clone() };
                (existing.id.as_deref() == Some(id.as_str()) && scoped).then_some(()).ok_or_else(unanswered)?;
                let expiry = expirations.get(&id);
                let receipt = match (expiry, ending(labels), labelled(labels, Label::Project)) {
                    (expected, Some(LifetimeDiscriminants::Expiring), _) => {
                        let matching = match expected {
                            Some((deadline, _)) => Expiry::observed(labels).as_ref() == Some(deadline),
                            None => labelled(labels, Label::Expiry).is_none(),
                        };
                        matching.then_some(()).ok_or_else(unanswered)?;
                        let current = held(&home.path(Location::Deadline { id: &id })).await?;
                        let deadline = due(current.as_ref(), labels).ok_or_else(unanswered)?;
                        let elapsed = expected.map_or_else(|| deadline < now, |(_, planned)| deadline <= *planned);
                        elapsed.then_some(()).ok_or_else(|| DockerError::DeadlineMoved { subject: id.clone(), deadline })?;
                        expected.map(|(observed, _)| (observed, deadline))
                    }
                    (None, _, Some(HELPER)) => {
                        let state = existing.state.as_ref().and_then(|state| state.status);
                        let expired = due(None, labels).is_some_and(|deadline| deadline < now);
                        if !expired && !matches!(state, Some(ContainerStateStatusEnum::CREATED | ContainerStateStatusEnum::STOPPED | ContainerStateStatusEnum::EXITED | ContainerStateStatusEnum::DEAD))
                        {
                            return Ok(());
                        }
                        None
                    }
                    _ => return Err(unanswered()),
                };
                retired(docker, &id).await?;
                inspect_container(docker, &id).await?.is_none().then_some(()).ok_or_else(|| DockerError::Present { subject: id.clone() })?;
                match receipt {
                    Some((observed, deadline)) => stored(observed.record(home), &Record { deadline, accepted: 0 }).await,
                    None => Ok(()),
                }
            };
            cleared.await.err().map(|failure| (id, failure))
        })
        .buffer_unordered(bound.get())
        .filter_map(async |failed| failed)
        .collect::<BTreeMap<_, _>>()
        .await;
    let files = each(deadlines.into_iter().filter(|id| !failed.contains_key(id)).map(Ok), bound, async |id| match fs_err::tokio::remove_file(home.path(Location::Deadline { id: &id })).await {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(()),
        removal => Ok(removal?),
    })
    .await;
    let session_failures = session.await.into_iter().filter_map(Result::err).flatten().collect();
    let settled_sessions = NEVec::try_from_vec(session_failures).map_or(Validated::Good(()), Validated::Fail);
    let removals = NEVec::try_from_vec(failed.into_values().collect()).map_or(Validated::Good(()), Validated::Fail);
    removals.map3(files, settled_sessions, |(), (), ()| ()).ok()
}

pub async fn removed(docker: &Docker, home: &SessionHome, label: Option<&str>, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> { clear_scope(docker, home, label, None, bound).await }

pub async fn clear_fixture(docker: &Docker, project: &Project, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
    match project {
        Project::Fixture { label, home: Some(home), .. } => clear_scope(docker, home, Some(label.as_ref()), Some(project), bound).await,
        _ => Err(DockerError::UnscopedFixture { project: project.to_string() }.into()),
    }
}

async fn clear_scope(docker: &Docker, home: &SessionHome, label: Option<&str>, project: Option<&Project>, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
    let version = env!("CARGO_PKG_VERSION");
    let project = project.map(ToString::to_string);
    let scope = [(Label::Home, Some(home.as_str())), (Label::Engine, Some(version)), (Label::Session, label), (Label::Project, project.as_deref())];
    let owned = || filters("label", scope.iter().filter_map(|(key, value)| Some(format!("{key}={}", value.as_ref()?))).collect());
    let scoped = |labels: Option<&HashMap<String, String>>| {
        session_owner(labels).is_some_and(|(owner, engine, actual)| home.as_str() == owner && version == engine && label.is_none_or(|asked| asked == actual))
            && project.as_deref().is_none_or(|project| labelled(labels, Label::Project) == Some(project))
    };
    let containers = docker.list_containers(Some(ListContainersOptions { all: true, filters: Some(owned()), ..ListContainersOptions::default() }));
    let networks = docker.list_networks(Some(ListNetworksOptions { filters: Some(owned()) }));
    let volumes = listed_volumes(docker, owned());
    let (containers, networks, volumes) = future::join3(containers, networks, volumes).await;
    let (containers, networks, volumes) = Validated::from(containers.map_err(DockerError::from))
        .map3(Validated::from(networks.map_err(DockerError::from)), Validated::from(volumes), |containers, networks, volumes| (containers, networks, volumes))
        .ok()?;
    let (applications, containers): (Vec<_>, Vec<_>) =
        containers.into_iter().filter(|held| scoped(held.labels.as_ref())).partition(|held| labelled(held.labels.as_ref(), Label::Application).is_some());
    let ids = |held: Vec<ContainerSummary>| held.into_iter().map(|held| identified(&held).map(str::to_owned));
    let networks = networks
        .into_iter()
        .filter(|network| scoped(network.labels.as_ref()))
        .map(|network| network.id.ok_or_else(|| DockerError::Unanswered { subject: network.name.unwrap_or_else(|| home.to_string()) }));
    let volumes = volumes.into_iter().filter(|volume| scoped(Some(&volume.labels))).map(|volume| Ok(volume.name));
    each(ids(applications), bound, async |id| retired(docker, &id).await).await.ok()?;
    emptied(docker, ids(containers), networks, volumes, |labels| scoped(Some(labels)), bound).await.ok()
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
    match each(containers, bound, async |id| retired(docker, &id).await).await {
        Validated::Fail(failures) => Validated::Fail(failures),
        Validated::Good(()) => {
            let networks = each(networks, bound, async |id| network::remove(docker, &id, &id).await);
            let volumes = each(volumes, bound, async |name| match gone(docker.inspect_volume(&name).await)? {
                Some(held) if owns_volume(&held.labels) => gone(docker.remove_volume(&name, None::<RemoveVolumeOptions>).await).map(drop),
                Some(_) | None => Ok(()),
            });
            let (networks, volumes) = future::join(networks, volumes).await;
            networks.map2(volumes, |(), ()| ())
        }
    }
}

async fn each<F: Future<Output = Result<(), DockerError>>>(
    items: impl IntoIterator<Item = Result<String, DockerError>>,
    bound: NonZero<usize>,
    removal: impl Fn(String) -> F,
) -> Validated<(), DockerError> {
    let outcomes = stream::iter(items).map(async |item| removal(item?).await).buffer_unordered(bound.get()).collect::<Vec<_>>().await;
    outcomes.into_iter().collect()
}

fn expiring_labels() -> [String; 2] { [format!("{}={}", Label::Lifetime, LifetimeDiscriminants::Expiring), format!("{}={HELPER}", Label::Project)] }

pub fn renewing(containers: &[ContainerSummary]) -> impl Iterator<Item = (&ContainerSummary, &str)> {
    containers.iter().filter_map(|container| {
        let labels = container.labels.as_ref();
        let renew = Renew::deserialize(StrDeserializer::<value::Error>::new(labelled(labels, Label::Renew)?)).ok()?;
        let expires = ending(labels) == Some(LifetimeDiscriminants::Expiring);
        (expires && matches!(renew, Renew::Activity) && labelled(labels, Label::Time).is_some()).then_some((container, container.id.as_deref()?))
    })
}

#[must_use]
pub fn swept(observed: &Observation, now: Timestamp) -> Sweep {
    let Observation { containers, networks, volumes, deadlines, unread_deadlines, answered, home, sockets } = observed;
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
        let unread = unread_deadlines.contains(id);
        let deadline = (expiring && !unread).then(|| due(deadlines.get(id), labels)).flatten().filter(|&instant| instant < now);
        let helper = labelled(labels, Label::Project) == Some(HELPER);
        let ended = matches!(container.state, Some(ContainerSummaryStateEnum::CREATED | ContainerSummaryStateEnum::STOPPED | ContainerSummaryStateEnum::EXITED | ContainerSummaryStateEnum::DEAD));
        let stale = helper && !(expiring && unread) && (due(None, labels).is_some_and(|expires| expires < now) || ended && container.created.is_some_and(|created| created < previous));
        Some((id, expiring, deadline, Expiry::observed(labels), stale))
    });
    let (removed, staying): (Vec<_>, Vec<_>) = judged.partition(|(_, _, deadline, _, stale)| deadline.is_some() || *stale);
    let holding = staying.into_iter().filter_map(|(id, expiring, ..)| expiring.then_some(id)).collect::<BTreeSet<_>>();
    let expirations = removed.iter().filter_map(|(id, _, deadline, expiry, _)| Some(((*id).to_owned(), (expiry.clone()?, (*deadline)?)))).collect();
    let deadlines = deadlines.keys().filter(|id| !holding.contains(id.as_str()) && !unread_deadlines.contains(*id)).cloned().collect();
    Sweep { containers: removed.into_iter().map(|(id, ..)| id.to_owned()).collect(), deadlines, sessions, expirations }
}

fn engine_version(version: &str) -> bool { version.starts_with(|first: char| first.is_ascii_digit()) && version.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+')) }

fn session_owner(labels: Option<&HashMap<String, String>>) -> Option<(&str, &str, &str)> { Some((labelled(labels, Label::Home)?, labelled(labels, Label::Engine)?, labelled(labels, Label::Session)?)) }

fn ending(labels: Option<&HashMap<String, String>>) -> Option<LifetimeDiscriminants> {
    match labelled(labels, Label::Lifetime).map(|text| LifetimeDiscriminants::deserialize(StrDeserializer::<value::Error>::new(text))) {
        Some(Ok(ending)) => Some(ending),
        Some(Err(value::Error { .. })) | None => None,
    }
}
