use core::error::Error;
use core::mem::DropGuard;
use core::num::NonZero;
use core::time::Duration;
use std::error::Report;
use std::io;
use std::path::Path;

use backon::{BackoffBuilder, ExponentialBuilder};
use bollard::models::{ExecInspectResponse, RestartPolicyNameEnum};
use futures::future::LocalBoxFuture;
use futures::{FutureExt, Stream, StreamExt};
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use rustix::io::Errno;
use rustix::process::{self, Pid, kill_process, kill_process_group};
use serde::Deserialize;
use serde::de::{IntoDeserializer, value};
use tokio::io::{AsyncWriteExt, copy, sink};
use tokio::time::{sleep, timeout};
use zirbana_service_manager::supervision::Stop;
use zirbana_terminal::capture::Capture;

use super::events::{Action, Followed};
use super::{Container, Signal, StartFailure, State, health};
use crate::client::{Docker, ProjectClient};
use crate::errors::{DockerError, decode};
use crate::ownership::{Label, Namespace, Project};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Debug)]
pub struct Containers<Hold> {
    projects: NEVec<ProjectClient>,
    #[debug(skip)]
    hold: Hold,
}

impl<Hold: AsyncFn(&Path, LocalBoxFuture<'_, Result<(), DockerError>>) -> Result<bool, Box<dyn Error + Send + Sync>>> Containers<Hold> {
    pub fn new(docker: &Docker, projects: NEVec<Project>, hold: Hold) -> Self {
        Self { projects: projects.into_nonempty_iter().map(|project| docker.project(&project, NonZero::<usize>::MIN)).collect(), hold }
    }

    fn docker(&self) -> &ProjectClient { self.projects.first() }

    async fn current(&self, id: &str) -> Result<Option<Container>, DockerError> {
        Ok(self.docker().container(id).await?.filter(|container| {
            let is_ours = self.projects.iter().any(|client| client.project.is_current(container.labels(), &container.name));
            is_ours && matches!(container.restart_policy(), Some(RestartPolicyNameEnum::ALWAYS | RestartPolicyNameEnum::UNLESS_STOPPED))
        }))
    }
}

impl<Hold: AsyncFn(&Path, LocalBoxFuture<'_, Result<(), DockerError>>) -> Result<bool, Box<dyn Error + Send + Sync>>> Programs for Containers<Hold> {
    const KIND: Kind = Kind::Container;

    type Error = DockerError;

    fn changes(&self) -> impl Stream<Item = Change> {
        let projects = self.projects.iter().map(|client| client.project.clone()).collect();
        self.docker().follow(projects, Watchdog::PAUSE).filter_map(async |followed| match followed {
            Ok(Followed::Listed(listed)) => Some(Change::Listed(listed.into_iter().filter_map(|summary| summary.id).collect())),
            Ok(Followed::Changed(event)) => match event.action {
                Action::Started | Action::Updated | Action::Exited { .. } => Some(Change::Started(event.id)),
                Action::Signalled => Some(Change::Stopped(event.id)),
                Action::Removed => Some(Change::Removed(event.id)),
                Action::Created | Action::OutOfMemory | Action::Healthy | Action::Unhealthy | Action::Paused | Action::Resumed => None,
            },
            Err(error) => {
                tracing::warn!(error = %Report::new(error), "Docker stopped telling which containers start and end, so they are listed again");
                None
            }
        })
    }

    async fn probes(&self, id: &str) -> Result<Option<Probes>, DockerError> {
        let mut pauses = ExponentialBuilder::default().with_min_delay(Duration::from_secs(1)).with_max_delay(Duration::from_secs(32)).without_max_times().build();
        let launch = async |failure: StartFailure| {
            let starting = self.docker().launch(id).map(|started| started.map(drop)).boxed_local();
            let StartFailure::Volume { device } = failure else { return Ok(starting.await.map(|()| true)?) };
            let started = (self.hold)(&device, starting).await;
            if started.is_err()
                && let Err(error) = self.docker().stop(id).await
            {
                tracing::warn!(container = id, error = %Report::new(error), "could not end a container whose volume may belong to another machine");
            }
            started
        };
        let settled = loop {
            match self.current(id).await? {
                Some(container @ Container { state: State::Created | State::Refused(_) | State::Exited(_), .. }) if let Some(failure) = container.start_failure() => match launch(failure).await {
                    Ok(true) => tracing::info!(container = container.name, "started a container after its disk or network came"),
                    Ok(false) => tracing::info!(container = container.name, "a container stays down, as another machine has its volume"),
                    Err(error) => tracing::warn!(container = container.name, error = %Report::new(&*error), "a container still waits for its disk or network"),
                },
                Some(Container { state: State::Restarting(_), .. }) => (),
                settled => break settled,
            }
            sleep(pauses.next().unwrap_or_default()).await;
        };
        settled.filter(Container::is_active).map_or(Ok(None), |container| container.probes(&self.projects.first().project.namespace))
    }

    async fn observe(&self, id: &str) -> Result<Option<Process>, DockerError> {
        Ok(self.current(id).await?.filter(Container::is_running).and_then(|container| {
            let address = self.projects.iter().flat_map(|client| container.addresses(&client.project.network().name)).next();
            let labels = container.labels().cloned().unwrap_or_default();
            Some(Process { start: Start { at: Some(container.started?), .. }, name: container.name, address, labels })
        }))
    }

    async fn execute(&self, id: &str, words: &NEVec<String>) -> Result<(), DockerError> {
        let (command, mut process) = self.docker().commands(id).start(words, Capture::default()).await?;
        let unattended = self.docker().guard(command, "a liveness probe that took too long may go on in its container", kill_command);
        process.shutdown().await?;
        let ended = copy(&mut process, &mut sink()).await;
        drop(DropGuard::dismiss(unattended));
        Ok(ended.map(drop)?)
    }

    async fn restart(&self, id: &str) -> Result<(), DockerError> {
        let Some(container) = self.current(id).await?.filter(Container::is_running) else { return Ok(()) };
        let stop = container.inspection.config.as_ref().and_then(|config| stop_signal(config.stop_signal.as_deref()?)).unwrap_or(Signal::Term);
        send(&container, stop)?;
        if let Ok(replaced) = timeout(container.stop_timeout().unwrap_or(<Stop>::GRACE), self.docker().replaced(&container)).await {
            return replaced;
        }
        let still = self.docker().container(id).await?.filter(|current| current.is_running() && current.started == container.started);
        still.map_or(Ok(()), |still| send(&still, Signal::Kill))?;
        self.docker().replaced(&container).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Container {
    pub fn probes(&self, namespace: &Namespace) -> Result<Option<Probes>, DockerError> {
        let recorded = |label| namespace.value(self.labels(), label).map(str::as_bytes);
        let Some(liveness) = recorded(Label::Liveness) else { return Ok(None) };
        let readiness = recorded(Label::Readiness).map(|readiness| decode::<health::Probe>("recorded probe", readiness)).transpose()?.unwrap_or_default();
        Ok(Some(Probes { liveness: decode("recorded liveness probe", liveness)?, readiness: readiness.check, starts_within: readiness.within }))
    }
}

impl Docker {
    async fn replaced(&self, former: &Container) -> Result<(), DockerError> {
        const PAUSE: Duration = Duration::from_millis(100);
        while self.container(&former.id).await?.is_some_and(|current| current.is_active() && !(current.is_running() && current.started != former.started)) {
            sleep(PAUSE).await;
        }
        Ok(())
    }
}

fn stop_signal(name: &str) -> Option<Signal> {
    let name: value::StrDeserializer<'_, value::Error> = name.strip_prefix("SIG").unwrap_or(name).into_deserializer();
    Signal::deserialize(name).ok()
}

fn send(container: &Container, signal: Signal) -> Result<(), DockerError> {
    let process = container.inspection.state.as_ref().and_then(|state| Pid::from_raw(i32::try_from(state.pid?).ok()?));
    match process.zip(process::Signal::from_named_raw(signal as i32)).map(|(process, signal)| kill_process(process, signal)) {
        None | Some(Ok(()) | Err(Errno::SRCH)) => Ok(()),
        Some(Err(error)) => Err(io::Error::from(error).into()),
    }
}

async fn kill_command(docker: Docker, command: String) -> Result<(), DockerError> {
    let ExecInspectResponse { running: Some(true), pid: Some(leader), .. } = docker.api().inspect_exec(&command).await? else { return Ok(()) };
    let leader = i32::try_from(leader).ok().and_then(Pid::from_raw);
    Ok(leader.map_or(Ok(()), |leader| kill_process_group(leader, process::Signal::KILL)).map_err(io::Error::from)?)
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_service_manager::liveness::{Change, Kind, Liveness, Probes, Process, Programs, Question, Record, Records, Restarted, Start, Watchdog};
