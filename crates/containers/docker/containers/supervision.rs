use core::future::{pending, ready};
use core::{num::NonZero, pin::pin, time::Duration};
use std::{collections::HashMap, io, sync::Arc};

use bollard::models::{ContainerState, ContainerStateStatusEnum};
use bollard::query_parameters::{AttachContainerOptions, EventsOptions, LogsOptions, WaitContainerOptions};
use futures::future::{FusedFuture, OptionFuture};
use futures::{FutureExt, TryStreamExt};
use jiff::Timestamp;
use tokio::sync::Notify;
use tokio::time::{Instant, sleep_until};

use super::exec::{Exit, Limits, capture_logs};
use super::{id_of, instant};
use crate::client::within;
use crate::{Docker, DockerError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dispatch {
    Start,
    Retire,
}

#[derive(Debug)]
pub struct Outcome {
    pub ended: Timestamp,
    pub exit: Result<Exit, String>,
    pub timed_out: bool,
    pub output: Result<String, DockerError>,
}

enum Termination {
    Timely,
    Delayed,
    Forced,
}

enum Launch {
    Start,
    Running(Option<Instant>),
}

struct Completion {
    exit: Exit,
    ended: Timestamp,
    termination: Termination,
}

impl Completion {
    fn outcome(self, expired: Option<bool>, output: Result<String, DockerError>) -> Outcome {
        let timed_out = match self.termination {
            Termination::Forced => true,
            Termination::Timely => expired.unwrap_or(false),
            Termination::Delayed => expired.unwrap_or(true),
        };
        Outcome { ended: self.ended, exit: Ok(self.exit), timed_out, output }
    }
}

struct Command<'command> {
    docker: &'command Docker,
    id: &'command str,
    within: Option<Duration>,
    each_end: NonZero<usize>,
}

impl Command<'_> {
    async fn dispatch(&self, before_start: impl AsyncFnOnce() -> io::Result<Dispatch>) -> Result<Option<Outcome>, DockerError> {
        let Self { docker, id, each_end, .. } = *self;
        let output = docker.attach(id, AttachContainerOptions { stderr: true, ..AttachContainerOptions::default() }).await?.output;
        let accepted = Arc::new(Notify::new());
        let subscriber = docker.notify_on_headers(Arc::clone(&accepted));
        let mut waiting = pin!(subscriber.wait_once(id, Some(WaitContainerOptions { condition: "next-exit".to_owned() })));
        let (dispatch, waiting) = tokio::select! {
            biased;
            exit = &mut waiting => (Dispatch::Retire, ready(Ok(exit?)).left_future()),
            () = accepted.notified() => (before_start().await?, waiting.right_future()),
        };
        let launch = match dispatch {
            Dispatch::Start => Launch::Start,
            Dispatch::Retire => match self.retire().await? {
                Some(state) if state.running == Some(true) => Launch::Running(self.deadline(&state)),
                Some(state) if terminal(&state) || refusal(&state).is_some() => return self.recorded(&state, None).await.map(Some),
                Some(_) => return Err(DockerError::missing(format!("command state of {id}"))),
                None => {
                    let Some(exit) = self.removed_exit(Termination::Timely, waiting).await? else { return Ok(None) };
                    let output = within(self.collection_limit(), self.id, capture_logs(output, each_end)).await;
                    return Ok(Some(exit.outcome(None, output)));
                }
            },
        };
        Box::pin(self.follow(launch, waiting, capture_logs(output, each_end))).await
    }

    async fn retire(&self) -> Result<Option<ContainerState>, DockerError> {
        match self.state().await? {
            Some(state) if state.status == Some(ContainerStateStatusEnum::CREATED) && refusal(&state).is_none() => match self.docker.remove_stopped(self.id).await {
                Err(conflict) if conflict.status() == Some(409) => match self.state().await? {
                    Some(current) if current.status == Some(ContainerStateStatusEnum::CREATED) => Err(conflict),
                    current => Ok(current),
                },
                removed => removed.map(|()| None),
            },
            state => Ok(state),
        }
    }

    async fn was_started(&self) -> Result<bool, DockerError> {
        let filters = HashMap::from([("container".to_owned(), vec![self.id.to_owned()]), ("event".to_owned(), vec!["start".to_owned()])]);
        let now = Timestamp::now();
        let until = format!("{}.{:09}", now.as_second(), now.subsec_nanosecond());
        let options = EventsOptions { until: Some(until), filters: Some(filters), ..EventsOptions::default() };
        Ok(pin!(self.docker.api().events(Some(options))).try_next().await?.is_some())
    }

    async fn removed_exit(&self, termination: Termination, waiting: impl Future<Output = Result<Exit, DockerError>>) -> Result<Option<Completion>, DockerError> {
        let limit = self.collection_limit();
        let mut waiting = pin!(within(limit, self.id, waiting));
        let mut evidence = pin!(within(limit, self.id, self.was_started()));
        let (observed, evidence) = tokio::select! {
            biased;
            result = &mut waiting => (result, evidence.left_future()),
            event = &mut evidence => (waiting.await, ready(event).right_future()),
        };
        let exit = match observed {
            Ok(exit) if exit.status != 0 => Some(exit),
            result => evidence.await?.then_some(result).transpose()?,
        };
        Ok(exit.map(|exit| Completion { exit, ended: Timestamp::now(), termination }))
    }

    async fn state(&self) -> Result<Option<ContainerState>, DockerError> {
        self.docker.container(self.id).await?.map(|held| held.state.ok_or_else(|| DockerError::missing(format!("state of {}", self.id)))).transpose()
    }

    fn deadline(&self, state: &ContainerState) -> Option<Instant> {
        let limit = self.within?;
        let now = Instant::now();
        let elapsed = elapsed(state, Timestamp::now())?;
        now.checked_add(limit.saturating_sub(elapsed))
    }

    async fn start(&self) -> Result<(), DockerError> {
        match self.docker.api().start_container(self.id, None).await {
            Ok(_) => Ok(()),
            Err(source) => {
                let failure = DockerError::operation("start container", self.id)(source);
                match self.state().await {
                    Ok(Some(state)) if state.running == Some(true) || terminal(&state) => Ok(()),
                    Ok(None) | Err(_) if failure.status().is_none() && self.within.is_some() => pending().await,
                    Ok(None) | Err(_) if failure.status().is_none() && matches!(within(self.collection_limit(), self.id, self.was_started()).await, Ok(true)) => Ok(()),
                    _ => Err(failure),
                }
            }
        }
    }

    async fn expire(&self, confirmed: bool, waiting: impl Future<Output = Result<Exit, DockerError>>) -> Result<Option<Completion>, DockerError> {
        let limit = self.collection_limit();
        let kill = || within(limit, self.id, self.docker.api().kill_container(self.id, None));
        let mut stopping = pin!(kill());
        let mut waiting = pin!(within(limit, self.id, async { waiting.await.map(|exit| (exit, Timestamp::now())) }));
        let (killed, observed) = tokio::select! {
            biased;
            exit = &mut waiting => (stopping.await, ready(exit).left_future()),
            result = &mut stopping => (result, waiting.right_future()),
        };
        let stop = match killed {
            Err(error) if error.status() == Some(409) => match within(limit, self.id, self.retire()).await {
                Ok(Some(state)) if terminal(&state) && state.exit_code.is_some() => {
                    return Ok(Some(self.completion(&state, Termination::Delayed)));
                }
                Ok(Some(state)) if state.running == Some(true) => kill().await,
                Ok(None) if !confirmed => return self.removed_exit(Termination::Delayed, async { observed.await.map(|(exit, _)| exit) }).await,
                Err(failure) => Err(failure),
                _ => Err(error),
            },
            result => result,
        };
        match (stop, observed.await) {
            (Ok(()), Ok((exit, ended))) => Ok(Some(Completion { exit, ended, termination: Termination::Forced })),
            (Err(_), Ok((exit, _))) if !confirmed && exit.status == 0 && !within(limit, self.id, self.was_started()).await? => Ok(None),
            (Err(_), Ok((exit, ended))) => Ok(Some(Completion { exit, ended, termination: Termination::Delayed })),
            (Ok(()), Err(failure)) => match within(limit, self.id, self.state()).await {
                Ok(Some(state)) if terminal(&state) && state.exit_code.is_some() => Ok(Some(self.completion(&state, Termination::Forced))),
                _ => Err(failure),
            },
            (Err(failure), Err(_)) => Err(failure),
        }
    }

    async fn deadline_reached(&self, launch: &Launch, started: impl Future<Output = Result<(), DockerError>>) -> Result<(), DockerError> {
        let dispatch = self.within.and_then(|limit| Instant::now().checked_add(limit));
        let deadline = match launch {
            Launch::Running(deadline) => deadline.or(dispatch),
            Launch::Start => {
                let confirmed = async {
                    started.await?;
                    let state = OptionFuture::from(self.within.map(|_| self.state())).await.and_then(Result::ok).flatten();
                    Ok::<_, DockerError>(state.as_ref().and_then(|state| self.deadline(state)))
                };
                tokio::select! {
                    biased;
                    () = expiry(dispatch) => return Ok(()),
                    deadline = confirmed => deadline?.or(dispatch),
                }
            }
        };
        expiry(deadline).await;
        Ok(())
    }

    async fn follow(
        &self,
        launch: Launch,
        waiting: impl Future<Output = Result<Exit, DockerError>>,
        reading: impl Future<Output = Result<String, DockerError>>,
    ) -> Result<Option<Outcome>, DockerError> {
        let limit = self.collection_limit();
        let mut started = pin!(self.start().fuse());
        let (observed, state) = {
            let mut completing = pin!(async {
                let mut waiting = pin!(waiting);
                let due = tokio::select! {
                    biased;
                    due = self.deadline_reached(&launch, started.as_mut()) => due,
                    exit = &mut waiting => return Ok(Some(Completion { exit: exit?, ended: Timestamp::now(), termination: Termination::Timely })),
                };
                due?;
                self.expire(matches!(launch, Launch::Running(_)) || started.is_terminated(), waiting).await
            });
            let mut reading = pin!(reading);
            let (completed, capture) = tokio::select! {
                done = &mut completing => (done, reading.left_future()),
                captured = &mut reading => {
                    let done = tokio::select! {
                        biased;
                        done = &mut completing => done,
                        state = within(limit, self.id, self.state()), if self.within.is_none() => match state {
                            Ok(Some(state)) if terminal(&state) && state.exit_code.is_some() => Ok(Some(self.completion(&state, Termination::Timely))),
                            Ok(Some(state)) if refusal(&state).is_some() => return self.recorded(&state, None).await.map(Some),
                            Ok(None) => within(limit, self.id, completing).await,
                            _ => completing.await,
                        },
                    };
                    (done, ready(captured).right_future())
                }
            };
            let Some(completed) = completed.transpose() else { return Ok(None) };
            let mut collecting = pin!(within(limit, self.id, capture));
            let mut inspecting = pin!(within(limit, self.id, self.state()));
            let (state, output) = tokio::select! {
                state = &mut inspecting => (state, collecting.left_future()),
                captured = &mut collecting => (inspecting.await, ready(captured).right_future()),
            };
            let observed = match (completed, &state) {
                (Ok(completion), _) => Ok((completion, output.await)),
                (Err(_), Ok(Some(state))) if terminal(state) && state.exit_code.is_some() => Ok((self.completion(state, Termination::Timely), output.await)),
                (Err(failure), _) => Err(failure),
            };
            (observed, state)
        };
        match (state, observed) {
            (Ok(Some(state)), result) if terminal(&state) || refusal(&state).is_some() => self.recorded(&state, result.ok()).await.map(Some),
            (_, Ok((Completion { exit: Exit { status: 0, .. }, termination: Termination::Timely, .. }, _)))
                if matches!(launch, Launch::Start) && !started.is_terminated() && !within(limit, self.id, self.was_started()).await? =>
                Ok(None),
            (_, result) => result.map(|(completion, output)| Some(completion.outcome(None, output))),
        }
    }

    fn completion(&self, state: &ContainerState, termination: Termination) -> Completion {
        let finished = instant("command finish", state.finished_at.as_deref()).ok().flatten();
        let termination = match termination {
            Termination::Delayed if self.expired(state, finished) == Some(false) => Termination::Timely,
            other => other,
        };
        Completion { exit: Exit::from(state), ended: finished.unwrap_or_else(Timestamp::now), termination }
    }

    async fn recorded(&self, state: &ContainerState, observed: Option<(Completion, Result<String, DockerError>)>) -> Result<Outcome, DockerError> {
        match refusal(state) {
            Some(reason) => Ok(Outcome { ended: Timestamp::now(), exit: Err(reason.to_owned()), timed_out: false, output: Ok(String::new()) }),
            None => {
                let finished = instant("command finish", state.finished_at.as_deref()).ok().flatten();
                let expired = self.expired(state, finished);
                let (completion, output) = match observed {
                    Some((Completion { exit, ended, termination }, output)) => {
                        let exit = Exit { cause: exit.cause.or_else(|| Exit::from(state).cause), ..exit };
                        (Completion { exit, ended: finished.unwrap_or(ended), termination }, Some(output))
                    }
                    None => {
                        let exit = state.exit_code.map(|_| Exit::from(state)).ok_or_else(|| DockerError::missing(format!("exit code of {}", self.id)))?;
                        (Completion { exit, ended: finished.unwrap_or_else(Timestamp::now), termination: Termination::Timely }, None)
                    }
                };
                let output = match output {
                    Some(Ok(held)) => Ok(held),
                    lost => within(self.collection_limit(), self.id, self.logs(false)).await.map_err(|failure| lost.and_then(Result::err).unwrap_or(failure)),
                };
                Ok(completion.outcome(expired, output))
            }
        }
    }

    fn expired(&self, state: &ContainerState, finished: Option<Timestamp>) -> Option<bool> { Some(elapsed(state, finished?)? >= self.within?) }

    fn collection_limit(&self) -> Duration { self.docker.request_timeout().unwrap_or(Limits { .. }.within) }

    async fn logs(&self, follow: bool) -> Result<String, DockerError> {
        let logs = LogsOptions { follow, stdout: true, stderr: true, ..LogsOptions::default() };
        capture_logs(self.docker.api().logs(self.id, Some(logs)), self.each_end).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn supervise(
        &self,
        container: &str,
        within: Option<Duration>,
        each_end: NonZero<usize>,
        before_start: impl AsyncFnOnce() -> io::Result<Dispatch>,
    ) -> Result<Option<Outcome>, DockerError> {
        let Some(held) = self.container(container).await? else { return Ok(None) };
        let id = id_of(&held)?;
        let state = held.state.as_ref().ok_or_else(|| DockerError::missing(format!("state of {id}")))?;
        let command = Command { docker: self, id, within, each_end };
        match state.status {
            Some(ContainerStateStatusEnum::CREATED) if refusal(state).is_none() => command.dispatch(before_start).await,
            _ if terminal(state) || refusal(state).is_some() => command.recorded(state, None).await.map(Some),
            _ if state.running == Some(true) => Box::pin(command.follow(Launch::Running(command.deadline(state)), self.wait_once(id, None), command.logs(true))).await,
            _ => Err(DockerError::missing(format!("command state of {id}"))),
        }
    }
}

fn refusal(state: &ContainerState) -> Option<&str> { state.error.as_deref().filter(|reason| state.status == Some(ContainerStateStatusEnum::CREATED) && !reason.is_empty()) }

fn terminal(state: &ContainerState) -> bool {
    matches!(state.status, Some(ContainerStateStatusEnum::EXITED | ContainerStateStatusEnum::STOPPED))
        || state.status == Some(ContainerStateStatusEnum::DEAD) && instant("command start", state.started_at.as_deref()).ok().flatten().is_some()
}

async fn expiry(deadline: Option<Instant>) {
    match deadline {
        Some(until) if until > Instant::now() => sleep_until(until).await,
        Some(_) => (),
        None => pending().await,
    }
}

fn elapsed(state: &ContainerState, until: Timestamp) -> Option<Duration> {
    let began = instant("command start", state.started_at.as_deref()).ok().flatten()?;
    Duration::try_from(until.duration_since(began)).ok()
}
