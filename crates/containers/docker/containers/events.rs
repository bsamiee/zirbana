use core::{future::ready, time::Duration};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use bollard::models::{ContainerSummary, EventActor, EventMessage};
use bollard::query_parameters::EventsOptions;
use futures::{FutureExt, Stream, StreamExt, TryFutureExt, TryStreamExt, stream};
use jiff::Timestamp;
use tokio::time::sleep;

use super::{Exit, ExitCause, exit, instant};
use crate::client::{Docker, ProjectClient, filters};
use crate::errors::DockerError;
use crate::ownership::Project;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerEvent {
    pub at: Timestamp,
    pub id: String,
    pub name: String,
    pub labels: HashMap<String, String>,
    pub action: Action,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Created,
    Started,
    Exited { exit: Exit, restarts: bool },
    OutOfMemory,
    Healthy,
    Unhealthy,
    Paused,
    Resumed,
    Updated,
    Signalled,
    Removed,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Followed {
    Listed(Vec<ContainerSummary>),
    Changed(ContainerEvent),
}

impl ContainerEvent {
    fn read(EventMessage { action, actor, time_nano, .. }: EventMessage, out_of_memory: &mut BTreeSet<String>) -> Result<Option<Self>, DockerError> {
        let Some((action, EventActor { id: Some(id), attributes })) = action.zip(actor) else { return Ok(None) };
        let at = time_nano.and_then(|time| Timestamp::from_nanosecond(time.into()).ok()).ok_or_else(|| DockerError::missing(format!("time of `{action}` of container {id}")))?;
        let mut labels = attributes.unwrap_or_default();
        let action = match action.as_str() {
            "create" => Action::Created,
            "start" => {
                out_of_memory.remove(&id);
                Action::Started
            }
            "oom" => {
                out_of_memory.insert(id.clone());
                Action::OutOfMemory
            }
            "die" => {
                let status = labels.remove("exitCode").and_then(|code| code.parse().ok()).ok_or_else(|| DockerError::missing(format!("exit status of container {id}")))?;
                let restarts = labels.remove("restarting").is_some_and(|restarting| restarting == "true");
                Action::Exited { exit: exit(status, out_of_memory.contains(&id).then_some(ExitCause::OutOfMemory)), restarts }
            }
            "health_status: healthy" => Action::Healthy,
            "health_status: unhealthy" => Action::Unhealthy,
            "pause" => Action::Paused,
            "unpause" => Action::Resumed,
            "update" => Action::Updated,
            "kill" => Action::Signalled,
            "destroy" => {
                out_of_memory.remove(&id);
                Action::Removed
            }
            _ => return Ok(None),
        };
        let name = labels.remove("name").unwrap_or_default();
        labels.retain(|key, _| !matches!(key.as_str(), "execDuration" | "image" | "signal"));
        Ok(Some(Self { at, id, name, labels, action }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ProjectClient {
    pub fn events(&self, since: Timestamp) -> impl Stream<Item = Result<ContainerEvent, DockerError>> + Send + use<> {
        let project = self.project.clone();
        self.changes(containers(), since).try_filter(move |event| ready(project.owns(Some(&event.labels))))
    }
}

impl Docker {
    pub fn follow(&self, projects: Vec<Project>, pause: Duration) -> impl Stream<Item = Result<Followed, DockerError>> + Send + use<> {
        let (docker, projects) = (self.clone(), Arc::<[Project]>::from(projects));
        let listings = stream::repeat_with(move || {
            let (docker, projects) = (docker.clone(), Arc::clone(&projects));
            let listing = async move {
                const CLOCK: &str = "system time of the engine";
                let now = instant(docker.api().info().await?.system_time.as_deref()).map_err(|source| DockerError::malformed(CLOCK, source))?;
                let since = now.ok_or_else(|| DockerError::missing(CLOCK))?;
                let mut listed = docker.containers(HashMap::new()).await?;
                listed.retain(|summary| projects.iter().any(|project| project.manages(summary.labels.as_ref())));
                let changed = docker.changes(containers(), since).try_filter(move |event| ready(projects.iter().any(|project| project.owns(Some(&event.labels)))));
                Ok::<_, DockerError>(stream::iter([Ok(Followed::Listed(listed))]).chain(changed.map_ok(Followed::Changed)))
            };
            listing.try_flatten_stream().chain(async move { sleep(pause).await }.into_stream().filter_map(|()| ready(None)))
        });
        listings.flatten()
    }

    pub(super) fn changes(&self, selected: HashMap<String, Vec<String>>, since: Timestamp) -> impl Stream<Item = Result<ContainerEvent, DockerError>> + Send + use<> {
        let since = format!("{}.{:09}", since.as_second(), since.subsec_nanosecond());
        let mut out_of_memory = BTreeSet::new();
        let messages = self.api().events(Some(EventsOptions { since: Some(since), until: None, filters: Some(selected) }));
        messages.map_err(DockerError::from).try_filter_map(move |message| ready(ContainerEvent::read(message, &mut out_of_memory)))
    }
}

fn containers() -> HashMap<String, Vec<String>> { filters("type", vec!["container".to_owned()]) }
