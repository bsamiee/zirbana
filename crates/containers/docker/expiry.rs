use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use bollard::models::{ContainerInspectResponse, ContainerSummary, ContainerSummaryStateEnum};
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
    time: SignedDuration,
    renews_on_activity: bool,
}

impl Lifetime {
    pub fn new(time: SignedDuration, renews_on_activity: bool) -> Result<Self, DockerError> { time.is_positive().then_some(Self { time, renews_on_activity }).ok_or(DockerError::Lifetime { time }) }

    fn hash(&self, project: &Project, identity: &str) -> String {
        let Self { time, renews_on_activity } = self;
        hex::encode(Hash::hash(format!("{}\n{project}\n{identity}\n{time}\n{renews_on_activity}", project.namespace).as_bytes()))
    }

    #[must_use]
    pub fn record(&self, project: &Project, identity: &str, deadlines: &Path) -> PathBuf { record(deadlines, &self.hash(project, identity)) }

    #[must_use]
    pub fn labels(&self, project: &Project, identity: &str, deadline: Timestamp) -> HashMap<String, String> {
        let renewal = self.renews_on_activity.then(|| (Label::Renew, "activity".to_owned()));
        [(Label::Time, self.time.to_string()), (Label::Expiry, self.hash(project, identity)), (Label::Deadline, deadline.to_string())]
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
            name_of(held) == Some(name) && project.owns(labels(held)) && lifetime.is_none_or(|lifetime| lifetime == hash)
        };
        let standing = observed.iter().find(same).and_then(|held| due(&project.namespace, held.id.as_ref().and_then(|id| deadlines.get(id)), labels(held)));
        Ok(standing.map_or_else(|| now.checked_add(self.time), Ok)?)
    }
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
        let time = namespace.value(labels, Label::Time).map(|time| Lifetime::new(time.parse()?, true).map(|lifetime| lifetime.time)).transpose()?;
        match (time.zip(accepted), held) {
            (None, _) => Ok(None),
            (Some((_, accepted)), None) => Ok(due(namespace, None, labels).map(|at| Self { at, accepted })),
            (Some((_, accepted)), Some(held)) if accepted < held.accepted => Ok(Some(Self { at: held.at, accepted })),
            (Some((_, accepted)), Some(held)) if accepted == held.accepted => Ok(None),
            (Some((time, accepted)), Some(held)) => Ok(Some(Self { at: now.checked_add(time)?.max(held.at), accepted })),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Sweep<'sweep> {
    pub namespace: &'sweep Namespace,
    pub home: &'sweep str,
    pub deadlines: &'sweep Path,
    pub now: Timestamp,
    pub helpers_before: Timestamp,
    pub bound: NonZero<usize>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn remove_expired(&self, sweep: Sweep<'_>) -> Result<(), NEVec<DockerError>> {
        let (containers, records) = future::join(self.expiring(&sweep), recorded(sweep.deadlines)).await;
        let (containers, records) = Validated::from(containers).map2(Validated::from(records), |containers, records| (containers, records)).ok()?;
        let expiring = stream::iter(containers).map(async |container| (self.expire(&sweep, &container).await, container.id));
        let (mut failures, mut holding) = (Vec::new(), BTreeSet::new());
        for (expired, id) in expiring.buffer_unordered(sweep.bound.get()).collect::<Vec<_>>().await {
            holding.extend(id.filter(|_| !matches!(expired, Ok(true))));
            failures.extend(expired.err().into_iter().flatten());
        }
        let clearing = stream::iter(records.into_iter().filter(|id| !holding.contains(id))).map(async |id| match fs_err::tokio::remove_file(sweep.deadlines.join(id)).await {
            Err(absent) if absent.kind() == ErrorKind::NotFound => None,
            removal => removal.err().map(DockerError::from),
        });
        failures.extend(clearing.buffer_unordered(sweep.bound.get()).filter_map(async |uncleared| uncleared).collect::<Vec<_>>().await);
        all(failures)
    }

    async fn expiring(&self, Sweep { namespace, home, .. }: &Sweep<'_>) -> Result<Vec<ContainerSummary>, DockerError> {
        let selected = [namespace.key(Label::Time), format!("{}={}", namespace.key(Label::Project), Project::helper((*namespace).clone()))];
        let listed = future::join_all(selected.map(|label| self.containers(filters("label", vec![label])))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let ours = |held: &ContainerSummary| {
            let labels = held.labels.as_ref();
            namespace.value(labels, Label::Session).is_none() || namespace.value(labels, Label::Home) == Some(home)
        };
        Ok(listed.into_iter().flatten().filter(ours).unique_by(|held| held.id.clone()).collect())
    }

    async fn expire(&self, &Sweep { namespace, deadlines, now, helpers_before, .. }: &Sweep<'_>, container: &ContainerSummary) -> Result<bool, NEVec<DockerError>> {
        let (id, labels) = (summary_id(container)?, container.labels.as_ref());
        if namespace.value(labels, Label::Time).is_none() {
            let ended = matches!(container.state, Some(ContainerSummaryStateEnum::CREATED | ContainerSummaryStateEnum::STOPPED | ContainerSummaryStateEnum::EXITED | ContainerSummaryStateEnum::DEAD));
            let stale = due(namespace, None, labels).is_some_and(|at| at < now) || ended && container.created.is_some_and(|created| created < helpers_before.as_second());
            return if stale { Ok(self.remove_confirmed(id).await.map(|()| true)?) } else { Ok(false) };
        }
        let held = match namespace.value(labels, Label::Renew) {
            Some(_) => {
                let (held, next) = self.renewal(namespace, deadlines, container, now).await?;
                next.or(held)
            }
            None => Deadline::read(&deadlines.join(id)).await?,
        };
        let Some(at) = due(namespace, held.as_ref(), labels).filter(|&at| at < now) else { return Ok(false) };
        if let Some(lifetime) = namespace.value(labels, Label::Expiry) {
            Deadline { at, accepted: 0 }.write(record(deadlines, lifetime)).await?;
        }
        self.remove_confirmed(id).await.map(|()| true).map_err(NEVec::from)
    }

    pub async fn renew(&self, namespace: &Namespace, deadlines: &Path, container: &ContainerSummary, now: Timestamp) -> Result<Option<Deadline>, NEVec<DockerError>> {
        self.renewal(namespace, deadlines, container, now).await.map(|(_, next)| next)
    }

    async fn renewal(&self, namespace: &Namespace, deadlines: &Path, container: &ContainerSummary, now: Timestamp) -> Result<(Option<Deadline>, Option<Deadline>), NEVec<DockerError>> {
        let id = summary_id(container)?;
        let file = deadlines.join(id);
        let sampling = (container.state == Some(ContainerSummaryStateEnum::RUNNING)).then(|| self.accepted_connections(namespace, id));
        let (sampled, held) = future::join(OptionFuture::from(sampling), Deadline::read(&file)).await;
        let (accepted, held) = Validated::from(sampled.transpose().map(Option::flatten)).map2(Validated::from(held), |accepted, held| (accepted, held)).ok()?;
        let next = Deadline::renewed(held.as_ref(), namespace, container, accepted, now)?;
        if let Some(next) = &next {
            next.write(file).await?;
        }
        Ok((held, next))
    }
}

async fn recorded(deadlines: &Path) -> Result<Vec<String>, DockerError> {
    let mut entries = match fs_err::tokio::read_dir(deadlines).await {
        Err(absent) if absent.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let mut ids = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        let regular = entry.file_type().await?.is_file();
        ids.extend(entry.file_name().into_string().ok().filter(|name| regular && !name.starts_with('.')));
    }
    Ok(ids)
}

pub(crate) fn helper_labels(namespace: &Namespace, within: Duration) -> Result<HashMap<String, String>, DockerError> {
    let deadline = Timestamp::now().checked_add(SignedDuration::try_from(within)?)?;
    Ok(Project::helper(namespace.clone()).labels().into_iter().chain([(namespace.key(Label::Deadline), deadline.to_string())]).collect())
}

fn record(deadlines: &Path, lifetime: &str) -> PathBuf {
    let file = url::form_urlencoded::byte_serialize(lifetime.as_bytes()).collect::<String>();
    deadlines.join(format!(".expiry.{file}"))
}

fn due(namespace: &Namespace, held: Option<&Deadline>, labels: Option<&HashMap<String, String>>) -> Option<Timestamp> {
    held.map(|held| held.at).or_else(|| namespace.value(labels, Label::Deadline)?.parse().ok())
}
