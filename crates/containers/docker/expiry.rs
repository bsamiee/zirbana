use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};

use bollard::errors::Error;
use bollard::models::{ContainerInspectResponse, ContainerSummary, ContainerSummaryStateEnum};
use bollard::query_parameters::RemoveContainerOptions;
use futures::future;
use futures::future::OptionFuture;
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use tokio::sync::OnceCell;
use tokio::task;
use zirbana_filesystem::existing;

use crate::client::{Docker, joined};
use crate::containers::{labels, name_of, summary_id};
use crate::errors::{DockerError, all, decode, found};
use crate::projects::{Label, Namespace, Project, each, filters};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LIFETIME]

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display("{time}{}", if *renews_on_activity { " after activity" } else { "" })]
pub struct Lifetime {
    time: SignedDuration,
    renews_on_activity: bool,
}

impl Lifetime {
    pub fn new(time: SignedDuration, renews_on_activity: bool) -> Result<Self, DockerError> { time.is_positive().then_some(Self { time, renews_on_activity }).ok_or(DockerError::Lifetime { time }) }

    fn of(namespace: &Namespace, container: &ContainerSummary) -> Result<Option<Self>, DockerError> {
        let labels = container.labels.as_ref();
        let Some(time) = namespace.value(labels, Label::Time) else { return Ok(None) };
        let time = time.parse::<SignedDuration>().map_err(|source| DockerError::malformed(format!("lifetime of container {}", container.id.as_deref().unwrap_or_default()), source))?;
        Self::new(time, namespace.value(labels, Label::Renew).is_some()).map(Some)
    }

    #[must_use]
    pub fn labels(&self, namespace: &Namespace, deadline: Timestamp) -> HashMap<String, String> {
        let renewal = self.renews_on_activity.then(|| (Label::Renew, "activity".to_owned()));
        namespace.keyed([(Label::Time, self.time.to_string()), (Label::Deadline, deadline.to_string())].into_iter().chain(renewal)).collect()
    }

    pub fn deadline(
        &self,
        project: &Project,
        name: &str,
        observed: &[ContainerInspectResponse],
        deadlines: &BTreeMap<String, Deadline>,
        now: Timestamp,
    ) -> Result<Timestamp, DockerError> {
        let namespace = &project.namespace;
        let has_this_lifetime = |held: &ContainerInspectResponse| {
            let renews_on_activity = namespace.value(labels(held), Label::Renew).is_some();
            namespace.value(labels(held), Label::Time).is_none_or(|time| time == self.time.to_string() && renews_on_activity == self.renews_on_activity)
        };
        let predecessor = observed.iter().find(|held| name_of(held) == Some(name) && project.owns(labels(held)) && has_this_lifetime(held));
        let standing = predecessor.and_then(|held| {
            let recorded = held.id.as_ref().and_then(|id| deadlines.get(id));
            recorded.map(|record| record.at).or_else(|| labelled(namespace, labels(held)))
        });
        Ok(standing.map_or_else(|| now.checked_add(self.time), Ok)?)
    }

    pub fn renewed(&self, held: Option<&Deadline>, labelled: Option<Timestamp>, accepted: Option<u64>, now: Timestamp) -> Result<Deadline, DockerError> {
        let Some(held) = held else {
            let at = labelled.filter(|&at| at >= now).map_or_else(|| now.checked_add(self.time), Ok)?;
            return Ok(Deadline { at, accepted: accepted.unwrap_or_default(), .. });
        };
        let accepted = accepted.unwrap_or(held.accepted);
        let since_record = accepted.checked_sub(held.accepted).unwrap_or(accepted);
        let at = if since_record > 0 { now.checked_add(self.time)?.max(held.at) } else { held.at };
        Ok(Deadline { at, accepted, ..held.clone() })
    }

    #[must_use]
    pub fn has_ended(&self, record: &[u8]) -> bool { record == self.to_string().as_bytes() }
}

// --- [RECORDS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deadline {
    pub at: Timestamp,
    pub accepted: u64,
    pub engine: Option<String> = None,
}

impl Deadline {
    pub async fn read(file: &Path) -> Result<Option<Self>, DockerError> { existing(fs_err::tokio::read(file).await)?.map(|bytes| Self::decode(file, &bytes)).transpose() }

    pub fn decode(file: &Path, bytes: &[u8]) -> Result<Self, DockerError> { decode(&file.display().to_string(), bytes) }

    async fn read_or_discard(file: &Path) -> Result<Option<Self>, DockerError> {
        match Self::read(file).await {
            Err(unreadable @ DockerError::Decode { .. }) => {
                discard(file).await?;
                Err(unreadable)
            }
            read => read,
        }
    }
}

// --- [SWEEP]

#[derive(Debug, Clone, Copy)]
pub struct Sweep<'sweep> {
    pub namespace: &'sweep Namespace,
    pub home: &'sweep str,
    pub deadlines: &'sweep Path,
    pub now: Timestamp,
    pub bound: NonZero<usize>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONTAINERS]

impl Docker {
    pub async fn remove_expired(&self, sweep: Sweep<'_>) -> Result<(), NEVec<DockerError>> {
        let (helpers, expired) = future::join(self.remove_ended_helpers(&sweep), self.sweep_deadlines(&sweep)).await;
        all(helpers.err().into_iter().chain(expired.err()).flatten().collect())
    }

    async fn remove_ended_helpers(&self, sweep: &Sweep<'_>) -> Result<(), NEVec<DockerError>> {
        let helpers = self.project_containers(&Project::helper(sweep.namespace.clone())).await?;
        let ended = helpers.iter().filter(|helper| helper.state != Some(ContainerSummaryStateEnum::RUNNING));
        each(ended.map(|helper| self.remove_unless_running(helper)).collect(), sweep.bound).await.map(drop)
    }

    async fn remove_unless_running(&self, container: &ContainerSummary) -> Result<(), DockerError> {
        let options = RemoveContainerOptions { force: false, v: true, ..RemoveContainerOptions::default() };
        match self.api().remove_container(summary_id(container)?, Some(options)).await {
            Err(Error::DockerResponseServerError { status_code: 409, .. }) => Ok(()),
            removal => found(removal).map(drop),
        }
    }

    async fn sweep_deadlines(&self, sweep: &Sweep<'_>) -> Result<(), NEVec<DockerError>> {
        let &Sweep { namespace, home, deadlines, bound, .. } = sweep;
        let recorded = recorded(deadlines).await?;
        let listed = self.containers(filters("label", vec![namespace.key(Label::Time)])).await?;
        let is_swept_here = |held: &&ContainerSummary| {
            let labels = held.labels.as_ref();
            namespace.value(labels, Label::Session).is_none() || namespace.value(labels, Label::Home) == Some(home)
        };
        let engine = OnceCell::new();
        let ids = listed.iter().filter_map(|held| held.id.as_deref()).collect::<BTreeSet<_>>();
        let expiring = listed.iter().filter(is_swept_here).map(|container| self.expire(sweep, &engine, container));
        let absent = recorded.iter().filter(|id| !ids.contains(id.as_str())).map(|id| self.release_record(sweep, &engine, id));
        let (expired, released) = future::join(each(expiring.collect(), bound), each(absent.collect(), bound)).await;
        all(expired.err().into_iter().chain(released.err()).flatten().collect())
    }

    async fn expire(&self, sweep: &Sweep<'_>, engine: &OnceCell<Option<String>>, container: &ContainerSummary) -> Result<(), DockerError> {
        let &Sweep { namespace, deadlines, now, .. } = sweep;
        let (id, labels) = (summary_id(container)?, container.labels.as_ref());
        let Some(lifetime) = Lifetime::of(namespace, container)? else { return Ok(()) };
        let file = deadlines.join(id);
        let held = Deadline::read_or_discard(&file).await?;
        let deadline = if lifetime.renews_on_activity { Some(self.renew(sweep, engine, container, lifetime, held).await?) } else { held };
        let is_due = deadline.map(|record| record.at).or_else(|| labelled(namespace, labels)).is_some_and(|at| at < now);

        let stated = namespace.value(labels, Label::Project).zip(namespace.value(labels, Label::Name));
        let ended = stated.map(|(project, identity)| ended_lifetime(&Project::new(namespace.clone(), project), identity, deadlines));
        if is_due {
            OptionFuture::from(ended.map(|ended| write(ended, lifetime.to_string().into_bytes()))).await.transpose()?;
            self.stop_and_remove(id).await?;
            discard(&file).await
        } else {
            OptionFuture::from(ended.as_deref().map(discard)).await.unwrap_or(Ok(()))
        }
    }

    async fn renew(
        &self,
        &Sweep { namespace, deadlines, now, .. }: &Sweep<'_>,
        engine: &OnceCell<Option<String>>,
        container: &ContainerSummary,
        lifetime: Lifetime,
        held: Option<Deadline>,
    ) -> Result<Deadline, DockerError> {
        let id = summary_id(container)?;
        let is_running = container.state == Some(ContainerSummaryStateEnum::RUNNING);
        let sampled = OptionFuture::from(is_running.then(|| self.accepted_connections(namespace, id))).await.transpose()?;
        let next = lifetime.renewed(held.as_ref(), labelled(namespace, container.labels.as_ref()), sampled.flatten(), now)?;
        if held.as_ref() == Some(&next) {
            return Ok(next);
        }
        let engine = match next.engine {
            None => engine.get_or_try_init(|| self.identity()).await?.clone(),
            recorded => recorded,
        };
        let next = Deadline { engine, ..next };
        write(deadlines.join(id), serde_json::to_vec(&next)?).await?;
        Ok(next)
    }

    async fn release_record(&self, &Sweep { deadlines, now, .. }: &Sweep<'_>, engine: &OnceCell<Option<String>>, id: &str) -> Result<(), DockerError> {
        let file = deadlines.join(id);
        let is_elsewhere = match Deadline::read(&file).await {
            Ok(Some(Deadline { at, engine: Some(held), .. })) if at >= now => engine.get_or_try_init(|| self.identity()).await?.as_ref() != Some(&held),
            Ok(_) | Err(DockerError::Decode { .. }) => false,
            Err(unread) => return Err(unread),
        };
        if is_elsewhere { Ok(()) } else { discard(&file).await }
    }
}

fn labelled(namespace: &Namespace, labels: Option<&HashMap<String, String>>) -> Option<Timestamp> { namespace.value(labels, Label::Deadline)?.parse().ok() }

// --- [FILES]

#[must_use]
pub fn ended_lifetimes(project: &Project, deadlines: &Path) -> PathBuf { deadlines.join("ended").join(file_name(&format!("{}.{project}", project.namespace))) }

#[must_use]
pub fn ended_lifetime(project: &Project, identity: &str, deadlines: &Path) -> PathBuf { ended_lifetimes(project, deadlines).join(file_name(identity)) }

fn file_name(text: &str) -> String { url::form_urlencoded::byte_serialize(text.as_bytes()).collect() }

async fn recorded(deadlines: &Path) -> Result<Vec<String>, DockerError> {
    let folder = deadlines.to_owned();
    let listing = task::spawn_blocking(move || {
        let entries = existing(fs_err::read_dir(folder))?.into_iter().flatten();
        let files = entries.map(|entry| entry.and_then(|entry| Ok(entry.file_type()?.is_file().then(|| entry.file_name()))));
        files.filter_map(Result::transpose).collect::<io::Result<Vec<_>>>()
    });
    Ok(joined(listing.await)??.into_iter().filter_map(|name| name.into_string().ok()).collect())
}

async fn write(file: PathBuf, bytes: Vec<u8>) -> Result<(), DockerError> { Ok(joined(task::spawn_blocking(move || zirbana_filesystem::replace(&file, 0o600, bytes.as_slice())).await)??) }

async fn discard(file: &Path) -> Result<(), DockerError> { Ok(existing(fs_err::tokio::remove_file(file).await).map(drop)?) }
