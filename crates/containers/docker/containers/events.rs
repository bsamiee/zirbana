use core::{ops::ControlFlow, pin::pin};
use std::collections::{BTreeSet, HashMap};

use bollard::models::{EventActor, EventMessage};
use bollard::query_parameters::EventsOptions;
use futures::{StreamExt, TryStreamExt, stream::BoxStream};
use jiff::{SignedDuration, Timestamp};

use super::{Exit, ExitCause, instant};
use crate::client::subscription::{Interruption, Subscription, subscribe};
use crate::client::{Docker, ProjectClient};
use crate::errors::DockerError;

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

struct Events {
    filters: HashMap<String, Vec<String>>,
    since: Timestamp,
    latest: Timestamp,
    recent: BTreeSet<(Timestamp, String, String)>,
    out_of_memory: BTreeSet<String>,
}

impl Events {
    const ACTIONS: [&str; 11] = ["create", "destroy", "die", "health_status: healthy", "health_status: unhealthy", "kill", "oom", "pause", "start", "unpause", "update"];
    const OVERLAP: SignedDuration = SignedDuration::from_secs(1);

    fn resumption(&self) -> Timestamp { self.latest.checked_sub(Self::OVERLAP).unwrap_or(Timestamp::UNIX_EPOCH) }

    fn read(&mut self, EventMessage { action, actor, time_nano, .. }: EventMessage) -> Result<Option<ContainerEvent>, DockerError> {
        let Some((action, EventActor { id: Some(id), attributes })) = action.zip(actor) else { return Ok(None) };
        let at = time_nano.and_then(|time| Timestamp::from_nanosecond(time.into()).ok()).ok_or_else(|| DockerError::missing(format!("time of `{action}` of container {id}")))?;
        let is_news = self.recent.insert((at, id.clone(), action.clone()));
        self.latest = self.latest.max(at);
        let overlap = (self.resumption(), String::new(), String::new());
        self.recent = self.recent.split_off(&overlap);
        if at < self.since || !is_news {
            return Ok(None);
        }
        let mut labels = attributes.unwrap_or_default();
        let action = self.action(&id, &action, &mut labels)?;
        let name = labels.remove("name").unwrap_or_default();
        labels.retain(|key, _| !matches!(key.as_str(), "execDuration" | "image"));
        Ok(action.map(|action| ContainerEvent { at, id, name, labels, action }))
    }

    fn action(&mut self, id: &str, action: &str, attributes: &mut HashMap<String, String>) -> Result<Option<Action>, DockerError> {
        Ok(Some(match action {
            "create" => Action::Created,
            "start" => {
                self.out_of_memory.remove(id);
                Action::Started
            }
            "oom" => {
                self.out_of_memory.insert(id.to_owned());
                Action::OutOfMemory
            }
            "die" => {
                let status = attributes.remove("exitCode").and_then(|code| code.parse().ok()).ok_or_else(|| DockerError::missing(format!("exit status of container {id}")))?;
                let restarts = attributes.remove("restarting").is_some_and(|restarting| restarting == "true");
                Action::Exited { exit: Exit { status, cause: self.out_of_memory.contains(id).then_some(ExitCause::OutOfMemory) }, restarts }
            }
            "health_status: healthy" => Action::Healthy,
            "health_status: unhealthy" => Action::Unhealthy,
            "pause" => Action::Paused,
            "unpause" => Action::Resumed,
            "update" => Action::Updated,
            "kill" => Action::Signalled,
            "destroy" => {
                self.out_of_memory.remove(id);
                Action::Removed
            }
            _ => return Ok(None),
        }))
    }
}

impl Subscription for Events {
    type Item = ContainerEvent;
    type Record = EventMessage;

    fn open(&mut self, docker: &Docker) -> BoxStream<'static, Result<EventMessage, DockerError>> {
        let options = EventsOptions { since: Some(unix(self.resumption())), until: None, filters: Some(self.filters.clone()) };
        docker.api().events(Some(options)).map_err(DockerError::from).boxed()
    }

    fn admit(&mut self, message: EventMessage) -> Result<ControlFlow<Vec<ContainerEvent>, Vec<ContainerEvent>>, DockerError> {
        self.read(message).map(|event| ControlFlow::Continue(event.into_iter().collect()))
    }

    async fn resume(&mut self, docker: &Docker, _: Interruption) -> Result<ControlFlow<Vec<ContainerEvent>, Vec<ContainerEvent>>, DockerError> {
        let oldest = docker.oldest_event(None).await?.and_then(|oldest| oldest.time_nano);
        let is_complete = oldest.is_some_and(|oldest| i128::from(oldest) <= self.latest.as_nanosecond());
        is_complete.ok_or(DockerError::EventsLost { since: self.latest }).map(|()| ControlFlow::Continue(Vec::new()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ProjectClient {
    pub fn events(&self, since: Timestamp) -> impl futures::Stream<Item = Result<ContainerEvent, DockerError>> + Send + use<> {
        let selected = [("event", Events::ACTIONS.map(str::to_owned).into()), ("type", vec!["container".to_owned()])].map(|(key, values)| (key.to_owned(), values));
        let filters = self.project.filter().into_iter().chain(selected).collect();
        subscribe(self, Events { filters, since, latest: since, recent: BTreeSet::new(), out_of_memory: BTreeSet::new() })
    }
}

impl Docker {
    pub(super) async fn has_started(&self, id: &str) -> Result<bool, DockerError> {
        let filters = HashMap::from([("container".to_owned(), vec![id.to_owned()]), ("event".to_owned(), vec!["start".to_owned()])]);
        Ok(self.oldest_event(Some(filters)).await?.is_some())
    }

    async fn oldest_event(&self, filters: Option<HashMap<String, Vec<String>>>) -> Result<Option<EventMessage>, DockerError> {
        const CLOCK: &str = "system time of the engine";
        let now = instant(self.api().info().await?.system_time.as_deref()).map_err(|source| DockerError::malformed(CLOCK, source))?;
        let until = now.map(unix).ok_or_else(|| DockerError::missing(CLOCK))?;
        let options = EventsOptions { since: Some(unix(Timestamp::UNIX_EPOCH)), until: Some(until), filters };
        Ok(pin!(self.api().events(Some(options))).try_next().await?)
    }
}

fn unix(at: Timestamp) -> String { format!("{}.{:09}", at.as_second(), at.subsec_nanosecond()) }
