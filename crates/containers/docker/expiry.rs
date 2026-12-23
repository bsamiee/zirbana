use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use bollard::models::{ContainerInspectResponse, ContainerStateStatusEnum, ContainerSummary, ContainerSummaryStateEnum};
use bollard::query_parameters::ListContainersOptions;
use futures::future::OptionFuture;
use futures::{StreamExt, future, stream};
use hmac_sha256::Hash;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use tokio::task;
use validated::Validated;

use crate::client::{Docker, joined};
use crate::containers::{labels, name_of, summary_id};
use crate::errors::{DockerError, all, decode};
use crate::projects::{Label, Namespace, Project, filters};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lifetime {
    pub time: SignedDuration,
    pub renews_on_activity: bool,
}

impl Lifetime {
    #[must_use]
    pub fn hash(&self, project: &Project, identity: &str) -> LifetimeHash {
        let Self { time, renews_on_activity } = self;
        LifetimeHash(hex::encode(Hash::hash(format!("{project}\n{identity}\n{time}\n{renews_on_activity}").as_bytes())))
    }

    #[must_use]
    pub fn labels(&self, project: &Project, identity: &str, deadline: Timestamp) -> HashMap<String, String> {
        let renewal = self.renews_on_activity.then(|| (Label::Renew, "activity".to_owned()));
        [(Label::Time, self.time.to_string()), (Label::Expiry, self.hash(project, identity).0), (Label::Deadline, deadline.to_string())]
            .into_iter()
            .chain(renewal)
            .map(|(label, value)| (project.namespace.key(label), value))
            .collect()
    }

    pub fn deadline(
        &self,
        project: &Project,
        (name, identity): (&str, &str),
        observed: &[ContainerInspectResponse],
        deadlines: &BTreeMap<String, Deadline>,
        now: Timestamp,
    ) -> Result<Timestamp, DockerError> {
        let hash = self.hash(project, identity);
        let same = |held: &&ContainerInspectResponse| {
            let lifetime = project.label(labels(held), Label::Expiry);
            name_of(held) == Some(name) && project.owns(labels(held)) && lifetime.is_none_or(|lifetime| lifetime == hash.0)
        };
        let standing = observed.iter().find(same).and_then(|held| due(&project.namespace, held.id.as_ref().and_then(|id| deadlines.get(id)), labels(held)));
        Ok(standing.map_or_else(|| now.checked_add(self.time), Ok)?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub struct LifetimeHash(String);

impl LifetimeHash {
    #[must_use]
    pub fn path(&self, deadlines: &Path) -> PathBuf { deadlines.join(format!(".expiry.{self}")) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deadline {
    pub at: Timestamp,
    pub accepted: u64,
}

impl Deadline {
    pub async fn read(file: &Path) -> Result<Option<Self>, DockerError> {
        match fs_err::tokio::read(file).await {
            Ok(bytes) => Self::decode(file, &bytes).map(Some),
            Err(absent) if absent.kind() == ErrorKind::NotFound => Ok(None),
            Err(source) => Err(source.into()),
        }
    }

    pub fn decode(file: &Path, bytes: &[u8]) -> Result<Self, DockerError> { decode(&file.display().to_string(), bytes) }

    async fn write(&self, file: PathBuf) -> Result<(), DockerError> {
        let bytes = serde_json::to_vec(self)?;
        Ok(joined(task::spawn_blocking(move || zirbana_filesystem::replace(&file, 0o600, bytes.as_slice())).await)??)
    }

    pub fn renewed(held: Option<&Self>, namespace: &Namespace, container: &ContainerSummary, accepted: Option<u64>, now: Timestamp) -> Result<Option<Self>, DockerError> {
        let labels = container.labels.as_ref();
        let time = namespace.value(labels, Label::Time).map(str::parse::<SignedDuration>).transpose()?;
        match (time.zip(accepted), held) {
            (None, _) => Ok(None),
            (Some((_, accepted)), None) => Ok(due(namespace, None, labels).map(|at| Self { at, accepted })),
            (Some((_, accepted)), Some(held)) if accepted < held.accepted => Ok(Some(Self { at: held.at, accepted })),
            (Some((_, accepted)), Some(held)) if accepted == held.accepted => Ok(None),
            (Some((time, accepted)), Some(held)) => Ok(Some(Self { at: now.checked_add(time)?.max(held.at), accepted })),
        }
    }
}

#[derive(Debug, Default)]
pub struct Observation {
    pub containers: Vec<ContainerSummary>,
    pub deadlines: BTreeMap<String, Deadline>,
    pub unread: BTreeSet<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Expired {
    pub containers: BTreeSet<String>,
    pub deadlines: BTreeSet<String>,
    pub lifetimes: BTreeMap<String, (String, Timestamp)>,
}

impl Observation {
    pub fn renewable(&self, namespace: &Namespace) -> impl Iterator<Item = (&ContainerSummary, &str)> {
        self.containers.iter().filter_map(|container| {
            let labels = container.labels.as_ref();
            namespace.value(labels, Label::Renew).zip(namespace.value(labels, Label::Time))?;
            Some((container, container.id.as_deref()?))
        })
    }

    #[must_use]
    pub fn expired(&self, namespace: &Namespace, now: Timestamp, helpers_before: Timestamp) -> Expired {
        let helper = Project::helper(namespace.clone());
        let judged = self.containers.iter().filter_map(|container| {
            let (id, labels) = (container.id.as_deref()?, container.labels.as_ref());
            let expiring = namespace.value(labels, Label::Time).is_some();
            let unread = self.unread.contains(id);
            let past = (expiring && !unread).then(|| due(namespace, self.deadlines.get(id), labels)).flatten().filter(|&at| at < now);
            let ended = matches!(container.state, Some(ContainerSummaryStateEnum::CREATED | ContainerSummaryStateEnum::STOPPED | ContainerSummaryStateEnum::EXITED | ContainerSummaryStateEnum::DEAD));
            let stale = helper.owns(labels) && (due(namespace, None, labels).is_some_and(|at| at < now) || ended && container.created.is_some_and(|created| created < helpers_before.as_second()));
            Some((id, expiring, past, namespace.value(labels, Label::Expiry), stale))
        });
        let (removed, staying): (Vec<_>, Vec<_>) = judged.partition(|(_, _, past, _, stale)| past.is_some() || *stale);
        let holding = staying.into_iter().filter_map(|(id, expiring, ..)| expiring.then_some(id)).collect::<BTreeSet<_>>();
        Expired {
            containers: removed.iter().map(|(id, ..)| (*id).to_owned()).collect(),
            deadlines: self.deadlines.keys().filter(|id| !holding.contains(id.as_str())).cloned().collect(),
            lifetimes: removed.into_iter().filter_map(|(id, _, past, lifetime, _)| Some((id.to_owned(), (lifetime?.to_owned(), past?)))).collect(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn observe_expiring(&self, namespace: &Namespace, home: &str, deadlines: &Path, bound: NonZero<usize>) -> Result<(Observation, Vec<DockerError>), NEVec<DockerError>> {
        let selected = [namespace.key(Label::Time), format!("{}={}", namespace.key(Label::Project), Project::helper(namespace.clone()))];
        let listing = future::join_all(selected.map(async |label| {
            let options = ListContainersOptions { all: true, filters: Some(filters("label", vec![label])), ..ListContainersOptions::default() };
            self.api().list_containers(Some(options)).await.map_err(DockerError::from)
        }));
        let records = async {
            let mut entries = match fs_err::tokio::read_dir(deadlines).await {
                Err(absent) if absent.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
                entries => entries?,
            };
            let mut ids = Vec::new();
            while let Some(entry) = entries.next_entry().await? {
                let regular = entry.file_type().await?.is_file();
                ids.extend(entry.file_name().into_string().ok().filter(|name| regular && !name.starts_with('.')));
            }
            let read = stream::iter(ids).map(async |id| match Deadline::read(&deadlines.join(&id)).await {
                Ok(held) => Ok(held.map(|held| (id, held))),
                Err(failure) => Err((id, failure)),
            });
            Ok::<_, DockerError>(read.buffer_unordered(bound.get()).collect::<Vec<_>>().await)
        };
        let (listed, records) = future::join(listing, records).await;
        let listed = listed.into_iter().collect::<Validated<Vec<_>, _>>();
        listed
            .map2(Validated::from(records), |listed, records| {
                let ours = |container: &ContainerSummary| {
                    let labels = container.labels.as_ref();
                    namespace.value(labels, Label::Session).is_none() || namespace.value(labels, Label::Home) == Some(home)
                };
                let containers = listed.into_iter().flatten().filter(ours).unique_by(|container| container.id.clone()).collect();
                let (held, unread): (Vec<_>, Vec<_>) = records.into_iter().partition_result();
                let (unread, failures) = unread.into_iter().unzip();
                (Observation { containers, deadlines: held.into_iter().flatten().collect(), unread }, failures)
            })
            .ok()
    }

    pub async fn renew(&self, namespace: &Namespace, deadlines: &Path, container: &ContainerSummary, now: Timestamp) -> Result<Option<Deadline>, NEVec<DockerError>> {
        let id = summary_id(container)?;
        let file = deadlines.join(id);
        let sampling = (container.state == Some(ContainerSummaryStateEnum::RUNNING)).then(|| self.accepted_connections(namespace, id));
        let (sampled, held) = future::join(OptionFuture::from(sampling), Deadline::read(&file)).await;
        let (accepted, held) = Validated::from(sampled.transpose().map(Option::flatten)).map2(Validated::from(held), |accepted, held| (accepted, held)).ok()?;
        let next = Deadline::renewed(held.as_ref(), namespace, container, accepted, now)?;
        if let Some(next) = &next {
            next.write(file).await?;
        }
        Ok(next)
    }

    pub async fn remove_expired(&self, namespace: &Namespace, home: &str, deadlines: &Path, expired: Expired, now: Timestamp, bound: NonZero<usize>) -> Result<(), NEVec<DockerError>> {
        let Expired { containers, deadlines: records, lifetimes } = expired;
        let removing = stream::iter(containers).map(async |id| {
            let removed = self.remove_past_deadline(namespace, home, deadlines, (&id, lifetimes.get(&id)), now).await;
            removed.err().map(|failure| (id, failure))
        });
        let failed = removing.buffer_unordered(bound.get()).filter_map(async |outcome| outcome).collect::<BTreeMap<_, _>>().await;
        let cleared = records.into_iter().filter(|id| !failed.contains_key(id)).map(|id| deadlines.join(id));
        let clearing = stream::iter(cleared).map(async |file| match fs_err::tokio::remove_file(file).await {
            Err(absent) if absent.kind() == ErrorKind::NotFound => None,
            removal => removal.err().map(DockerError::from),
        });
        let uncleared = clearing.buffer_unordered(bound.get()).filter_map(async |outcome| outcome).collect::<Vec<_>>().await;
        all(failed.into_values().chain(uncleared).collect())
    }

    async fn remove_past_deadline(&self, namespace: &Namespace, home: &str, deadlines: &Path, (id, planned): (&str, Option<&(String, Timestamp)>), now: Timestamp) -> Result<(), DockerError> {
        let Some(held) = self.container(id).await? else { return Ok(()) };
        let labels = labels(&held);
        let changed = || DockerError::missing(format!("expiry of container {id}"));
        let ours = held.id.as_deref() == Some(id) && (namespace.value(labels, Label::Session).is_none() || namespace.value(labels, Label::Home) == Some(home));
        ours.ok_or_else(changed)?;
        if namespace.value(labels, Label::Time).is_some() {
            (namespace.value(labels, Label::Expiry) == planned.map(|(lifetime, _)| lifetime.as_str())).ok_or_else(changed)?;
            let current = Deadline::read(&deadlines.join(id)).await?;
            let at = due(namespace, current.as_ref(), labels).ok_or_else(changed)?;
            planned.map_or(at < now, |(_, planned)| at <= *planned).ok_or_else(|| DockerError::Renewed { container: id.to_owned(), at })?;
            self.remove_confirmed(id).await?;
            return match planned {
                Some((lifetime, _)) => Deadline { at, accepted: 0 }.write(LifetimeHash(lifetime.clone()).path(deadlines)).await,
                None => Ok(()),
            };
        }
        Project::helper(namespace.clone()).owns(labels).ok_or_else(changed)?;
        let status = held.state.as_ref().and_then(|state| state.status);
        let ended = matches!(status, Some(ContainerStateStatusEnum::CREATED | ContainerStateStatusEnum::STOPPED | ContainerStateStatusEnum::EXITED | ContainerStateStatusEnum::DEAD));
        if ended || due(namespace, None, labels).is_some_and(|at| at < now) { self.remove_confirmed(id).await } else { Ok(()) }
    }

    async fn remove_confirmed(&self, id: &str) -> Result<(), DockerError> {
        self.stop_and_remove(id).await?;
        self.container(id).await?.is_none().ok_or_else(|| DockerError::NotRemoved { subject: id.to_owned() })
    }
}

fn due(namespace: &Namespace, held: Option<&Deadline>, labels: Option<&HashMap<String, String>>) -> Option<Timestamp> {
    held.map(|held| held.at).or_else(|| namespace.value(labels, Label::Deadline)?.parse().ok())
}
