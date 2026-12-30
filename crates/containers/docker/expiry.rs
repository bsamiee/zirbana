use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::{error::Report, io};

use bollard::errors::Error;
use bollard::models::ContainerSummary;
use bollard::query_parameters::RemoveContainerOptions;
use futures::{future, future::OptionFuture};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use tokio::task;
use zirbana_filesystem::existing;
use zirbana_machine::Machine;

use crate::client::{Docker, filters, joined, run_bounded};
use crate::containers::{specification::ContainerSpec, summary_id};
use crate::errors::{DockerError, allow_missing, combine_failures, decode};
use crate::ownership::{Label, Namespace, Project};
use crate::projects::Observation;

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

    fn read(namespace: &Namespace, id: &str, labels: Option<&HashMap<String, String>>) -> Result<Option<Self>, DockerError> {
        let Some(time) = namespace.value(labels, Label::Time) else { return Ok(None) };
        let time = time.parse::<SignedDuration>().map_err(|source| DockerError::malformed(format!("lifetime of container {id}"), source))?;
        Self::new(time, namespace.value(labels, Label::Renew).is_some()).map(Some)
    }

    #[must_use]
    pub fn after(&self, now: Timestamp) -> Timestamp { now.checked_add(self.time).unwrap_or(Timestamp::MAX) }

    #[must_use]
    pub fn renewed(&self, held: Option<&Deadline>, labelled: Option<Timestamp>, accepted: Option<u64>, now: Timestamp) -> Deadline {
        let next = self.after(now);
        let held = held.copied().unwrap_or_else(|| Deadline { at: labelled.filter(|&at| at >= now).unwrap_or(next), accepted: accepted.unwrap_or_default() });
        let accepted = accepted.unwrap_or(held.accepted);
        let is_renewed = accepted > 0 && accepted != held.accepted;
        Deadline { at: if is_renewed { next.max(held.at) } else { held.at }, accepted }
    }
}

// --- [RECORDS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deadline {
    pub at: Timestamp,
    pub accepted: u64,
}

impl Deadline {
    pub async fn read(file: &Path) -> Result<Option<Self>, DockerError> { existing(fs_err::tokio::read(file).await)?.map(|bytes| Self::decode(file, &bytes)).transpose() }

    fn decode(file: &Path, bytes: &[u8]) -> Result<Self, DockerError> { decode(&file.display().to_string(), bytes) }
}

#[derive(Debug)]
pub struct Deadlines {
    lifetimes: BTreeMap<String, Lifetime>,
    ended: BTreeSet<String>,
    current: BTreeMap<String, (Lifetime, Timestamp)>,
}

impl Deadlines {
    pub async fn read(machine: &Machine, folder: &Path, Observation { project, containers, .. }: &Observation, lifetimes: BTreeMap<String, Lifetime>) -> Result<Self, DockerError> {
        let namespace = &project.namespace;
        let ended = lifetimes.iter().map(|(identity, lifetime)| (ended_lifetime(project, identity, folder), (identity, lifetime))).collect::<BTreeMap<_, _>>();
        let current = containers.iter().filter_map(|container| Some((folder.join(&container.id), (container, Lifetime::read(namespace, &container.id, container.labels()).ok()??))));
        let current = current.collect::<BTreeMap<_, _>>();
        let records = machine.contents::<Vec<u8>>(ended.keys().chain(current.keys()).map(PathBuf::as_path)).await?;
        let has_ended = |(file, (_, lifetime)): &(PathBuf, (&String, &Lifetime))| records.get(file).is_some_and(|record| *record == lifetime.to_string().into_bytes());
        let ended = ended.into_iter().filter(has_ended).map(|(_, (identity, _))| identity.clone()).collect();
        let current = current.into_iter().filter_map(|(file, (container, lifetime))| {
            let unreadable =
                |error: &DockerError| tracing::warn!(container = container.name, error = %Report::new(error), "its recorded deadline cannot be read, so the one it was created with counts");
            let recorded = records.get(&file).and_then(|record| Deadline::decode(&file, record).inspect_err(unreadable).ok()).map(|record| record.at);
            Some((container.name.clone(), (lifetime, recorded.or_else(|| deadline_label(namespace, container.labels()))?)))
        });
        Ok(Self { lifetimes, ended, current: current.collect() })
    }

    #[must_use]
    pub fn has_ended(&self, identity: &str) -> bool { self.ended.contains(identity) }

    #[must_use]
    pub fn limit(&self, spec: ContainerSpec, now: Timestamp) -> ContainerSpec {
        let Some(&lifetime) = self.lifetimes.get(&spec.identity) else { return spec };
        let inherited = spec.names().filter_map(|name| self.current.get(name)).find_map(|&(held, at)| (held == lifetime).then_some(at));
        spec.expiring(lifetime, inherited.unwrap_or_else(|| lifetime.after(now)))
    }
}

// --- [SWEEP]

#[derive(Debug, Clone, Copy)]
pub struct Sweep<'sweep> {
    pub engines: &'sweep [Docker],
    pub namespace: &'sweep Namespace,
    pub home: &'sweep str,
    pub deadlines: &'sweep Path,
    pub now: Timestamp,
    pub bound: NonZero<usize>,
}

impl Sweep<'_> {
    pub async fn remove_expired(&self) -> Result<(), NEVec<DockerError>> {
        let helpers = future::join_all(self.engines.iter().map(|engine| engine.remove_ended_helpers(self)));
        let (helpers, expired) = future::join(helpers, self.sweep_deadlines()).await;
        combine_failures(helpers.into_iter().chain([expired]).filter_map(Result::err).flatten().collect())
    }

    async fn sweep_deadlines(&self) -> Result<(), NEVec<DockerError>> {
        let &Self { engines, namespace, home, deadlines, now, bound } = self;
        let recorded = recorded_container_ids(deadlines).await?;
        let listing = engines.iter().map(async |engine| Ok::<_, DockerError>((engine, engine.containers(filters("label", vec![namespace.key(Label::Time)])).await?)));
        let (listed, unread): (Vec<_>, Vec<_>) = future::join_all(listing).await.into_iter().partition_result();
        let belongs_to_home = |held: &&ContainerSummary| {
            let labels = held.labels.as_ref();
            namespace.value(labels, Label::Session).is_none() || namespace.value(labels, Label::Home) == Some(home)
        };
        let ids = listed.iter().flat_map(|(_, held)| held).filter_map(|held| held.id.as_deref()).collect::<BTreeSet<_>>();
        let expiring = listed.iter().flat_map(|(engine, held)| held.iter().filter(belongs_to_home).map(move |container| engine.expire(self, container)));
        let is_every_engine_listed = !listed.is_empty() && unread.is_empty();
        let absent = recorded.iter().filter(|id| is_every_engine_listed && !ids.contains(id.as_str())).map(|id| remove_stale_record(deadlines.join(id), now));
        let (expired, released) = future::join(run_bounded(expiring.collect(), bound), run_bounded(absent.collect(), bound)).await;
        combine_failures(unread.into_iter().chain(expired.err().into_iter().chain(released.err()).flatten()).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONTAINERS]

impl ContainerSpec {
    #[must_use]
    pub fn expiring(mut self, lifetime: Lifetime, deadline: Timestamp) -> Self {
        let renewal = lifetime.renews_on_activity.then(|| (Label::Renew, "activity".to_owned()));
        let labels = [(Label::Time, lifetime.time.to_string()), (Label::Deadline, deadline.to_string())].into_iter().chain(renewal);
        self.body.labels.get_or_insert_default().extend(self.project.namespace.keyed(labels));
        self
    }
}

impl Docker {
    async fn remove_ended_helpers(&self, sweep: &Sweep<'_>) -> Result<(), NEVec<DockerError>> {
        let helpers = self.project_containers(&Project::helper(sweep.namespace.clone())).await?;
        let remove_unless_running = async |helper: &ContainerSummary| {
            let options = RemoveContainerOptions { force: false, v: true, ..RemoveContainerOptions::default() };
            match self.api().remove_container(summary_id(helper)?, Some(options)).await {
                Err(Error::DockerResponseServerError { status_code: 409, .. }) => Ok(()),
                removal => allow_missing(removal).map(drop),
            }
        };
        run_bounded(helpers.iter().map(remove_unless_running).collect(), sweep.bound).await.map(drop)
    }

    async fn expire(&self, &Sweep { namespace, deadlines, now, .. }: &Sweep<'_>, container: &ContainerSummary) -> Result<(), DockerError> {
        let (id, labels) = (summary_id(container)?, container.labels.as_ref());
        let Some(lifetime) = Lifetime::read(namespace, id, labels)? else { return Ok(()) };
        let (file, labelled) = (deadlines.join(id), deadline_label(namespace, labels));
        let held = match Deadline::read(&file).await {
            Err(unreadable @ DockerError::Malformed { .. }) => return discard(&file).await.and(Err(unreadable)),
            held => held?,
        };
        let deadline = if lifetime.renews_on_activity {
            let next = lifetime.renewed(held.as_ref(), labelled, self.accepted_connections(namespace, id).await?, now);
            if held != Some(next) {
                write(file.clone(), serde_json::to_vec(&next)?).await?;
            }
            Some(next)
        } else {
            held
        };
        let is_due = deadline.map(|record| record.at).or(labelled).is_some_and(|at| at < now);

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
}

fn deadline_label(namespace: &Namespace, labels: Option<&HashMap<String, String>>) -> Option<Timestamp> { namespace.value(labels, Label::Deadline)?.parse().ok() }

// --- [FILES]

fn ended_lifetime(project: &Project, identity: &str, deadlines: &Path) -> PathBuf { deadlines.join("ended").join(file_name(&format!("{}.{project}", project.namespace))).join(file_name(identity)) }

fn file_name(text: &str) -> String { url::form_urlencoded::byte_serialize(text.as_bytes()).collect() }

async fn recorded_container_ids(deadlines: &Path) -> Result<Vec<String>, DockerError> {
    let folder = deadlines.to_owned();
    let listing = task::spawn_blocking(move || {
        let entries = existing(fs_err::read_dir(folder))?.into_iter().flatten();
        let files = entries.map(|entry| entry.and_then(|entry| Ok(entry.file_type()?.is_file().then(|| entry.file_name()))));
        files.filter_map(Result::transpose).collect::<io::Result<Vec<_>>>()
    });
    Ok(joined(listing.await)??.into_iter().filter_map(|name| name.into_string().ok()).collect())
}

async fn write(file: PathBuf, bytes: Vec<u8>) -> Result<(), DockerError> { Ok(joined(task::spawn_blocking(move || zirbana_filesystem::replace(&file, Some(0o600), bytes.as_slice())).await)??) }

async fn discard(file: &Path) -> Result<(), DockerError> { Ok(existing(fs_err::tokio::remove_file(file).await).map(drop)?) }

async fn remove_stale_record(file: PathBuf, now: Timestamp) -> Result<(), DockerError> {
    match Deadline::read(&file).await {
        Ok(Some(Deadline { at, .. })) if at >= now => Ok(()),
        Ok(_) | Err(DockerError::Malformed { .. }) => discard(&file).await,
        Err(unread) => Err(unread),
    }
}
