use core::future::{pending, poll_fn, ready};
use core::pin::{Pin, pin};
use core::{num::NonZero, time::Duration};
use std::sync::Arc;

use bollard::models::{ContainerInspectResponse, ContainerStateStatusEnum};
use bollard::query_parameters::{AttachContainerOptions, LogsOptions, WaitContainerOptions};
use futures::future::{FusedFuture, MaybeDone, maybe_done};
use futures::{FutureExt, StreamExt};
use jiff::Timestamp;
use tokio::sync::Notify;
use tokio::time::{Instant, sleep, timeout};

use super::exec::{Exit, Limits, capture_logs};
use super::{id_of, instant};
use crate::client::{pauses, within};
use crate::{Docker, DockerError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dispatch {
    Start,
    Retire,
}

#[derive(Debug)]
pub enum Outcome {
    Exited { exit: Exit, at: Timestamp, timed_out: bool, output: Result<String, DockerError> },
    Refused { reason: String },
    Retired,
    Missing,
}

struct Ended {
    exit: Exit,
    at: Timestamp,
    ran: Option<Duration>,
}

enum State {
    Created,
    Refused(String),
    Running(Option<Duration>),
    Ended(Ended),
}

impl State {
    fn read(id: &str, held: ContainerInspectResponse) -> Result<Self, DockerError> {
        let state = held.state.ok_or_else(|| DockerError::missing(format!("state of container {id}")))?;
        let moment = |subject, stated: Option<&str>| instant(subject, stated).ok().flatten();
        let (began, finished) = (moment("command start", state.started_at.as_deref()), moment("command finish", state.finished_at.as_deref()));
        let ran = |until: Timestamp| Duration::try_from(until.duration_since(began?)).ok();
        let ended = || Self::Ended(Ended { exit: Exit::from(&state), at: finished.unwrap_or_else(Timestamp::now), ran: finished.and_then(ran) });
        match (state.status, state.exit_code) {
            (Some(ContainerStateStatusEnum::CREATED), _) => Ok(state.error.filter(|reason| !reason.is_empty()).map_or(Self::Created, Self::Refused)),
            (Some(ContainerStateStatusEnum::EXITED | ContainerStateStatusEnum::STOPPED), Some(_)) => Ok(ended()),
            (Some(ContainerStateStatusEnum::DEAD | ContainerStateStatusEnum::REMOVING), Some(_)) if began.is_some() => Ok(ended()),
            _ if state.running == Some(true) => Ok(Self::Running(ran(Timestamp::now()))),
            _ => Err(DockerError::missing(format!("command state of container {id}"))),
        }
    }
}

#[derive(Clone, Copy)]
enum Termination {
    Timely,
    Delayed,
    Forced,
}

impl Termination {
    fn timed_out(self, ran: Option<Duration>, limit: Option<Duration>) -> bool {
        match (self, ran.zip(limit)) {
            (Self::Forced, _) | (Self::Delayed, None) => true,
            (Self::Timely, None) => false,
            (Self::Timely | Self::Delayed, Some((ran, limit))) => ran >= limit,
        }
    }
}

#[derive(Clone, Copy)]
enum Stop {
    Killed,
    Gone,
    Recorded,
}

struct Command<'command> {
    docker: &'command Docker,
    id: &'command str,
    limit: Option<Duration>,
    each_end: NonZero<usize>,
}

impl Command<'_> {
    // --- [DISPATCH]

    async fn dispatch<E: From<DockerError>>(&self, before_start: impl AsyncFnOnce() -> Result<Dispatch, E>) -> Result<Outcome, E> {
        let output = self.docker.attach(self.id, AttachContainerOptions { stderr: true, ..AttachContainerOptions::default() }).await?.output;
        let accepted = Arc::new(Notify::new());
        let subscriber = self.docker.notify_on_headers(Arc::clone(&accepted));
        let mut exiting = pin!(maybe_done(stamped(subscriber.wait_once(self.id, Some(WaitContainerOptions { condition: "next-exit".to_owned() })))));
        let dispatch = tokio::select! {
            biased;
            () = exiting.as_mut() => Dispatch::Retire,
            () = accepted.notified() => before_start().await?,
        };
        let reading = capture_logs(output, self.each_end);
        let retired = match dispatch {
            Dispatch::Start => return Ok(Box::pin(self.follow(self.start(), exiting, reading)).await?),
            Dispatch::Retire => self.retire().await?,
        };
        Ok(match retired {
            Some(State::Refused(reason)) => Outcome::Refused { reason },
            Some(State::Running(_) | State::Ended(_)) => Box::pin(self.follow(ready(Ok(())), exiting, reading)).await?,
            Some(State::Created) | None => Box::pin(self.follow(pending(), exiting, reading)).await?,
        })
    }

    async fn start(&self) -> Result<(), DockerError> {
        let Err(refused) = self.docker.api().start_container(self.id, None).await else { return Ok(()) };
        let failure = DockerError::operation("start container", self.id)(refused);
        match (failure.status(), self.observe().await) {
            (_, Ok(Some(State::Running(_) | State::Ended(_)))) => Ok(()),
            (None, Ok(None) | Err(_)) => match self.limit {
                Some(_) => pending().await,
                None => matches!(self.bounded(self.docker.has_started(self.id)).await, Ok(true)).ok_or(failure),
            },
            (_, Ok(Some(State::Created | State::Refused(_)) | None) | Err(_)) => Err(failure),
        }
    }

    async fn retire(&self) -> Result<Option<State>, DockerError> {
        match self.observe().await? {
            Some(State::Created) => match self.docker.remove_stopped(self.id).await {
                Err(conflict) if conflict.status() == Some(409) => match self.observe().await? {
                    Some(State::Created) => Err(conflict),
                    current => Ok(current),
                },
                removed => removed.map(|()| None),
            },
            current => Ok(current),
        }
    }

    // --- [COMPLETION]

    async fn follow<Exiting: Future<Output = Result<(Exit, Timestamp), DockerError>>>(
        &self,
        starting: impl Future<Output = Result<(), DockerError>>,
        mut exiting: Pin<&mut MaybeDone<Exiting>>,
        reading: impl Future<Output = Result<String, DockerError>>,
    ) -> Result<Outcome, DockerError> {
        let (mut starting, mut reading) = (pin!(starting.fuse()), pin!(maybe_done(reading)));
        let overdue = tokio::select! {
            biased;
            due = self.overdue(starting.as_mut()) => Some(due),
            () = exiting.as_mut() => None,
            () = self.unanswered(reading.as_mut()) => None,
        };
        let (ending, termination) = match overdue {
            Some(Ok(())) => self.expire(exiting).await,
            Some(Err(failure)) => (Err(failure), Termination::Timely),
            None => (exiting.take_output().transpose(), Termination::Timely),
        };
        let is_confirmed = starting.is_terminated();
        let collecting = async {
            reading.as_mut().await;
            reading.as_mut().take_output().transpose().map(Option::unwrap_or_default)
        };
        match (self.bounded(self.observe()).await, ending) {
            (Ok(Some(State::Refused(reason))), _) => Ok(Outcome::Refused { reason }),
            (Ok(Some(State::Ended(ended))), _) => Ok(self.recorded(ended, termination, Some(self.bounded(collecting).await)).await),
            (_, Ok(Some((exit, at)))) if is_confirmed || exit.status != 0 || self.bounded(self.docker.has_started(self.id)).await? =>
                Ok(Outcome::Exited { exit, at, timed_out: termination.timed_out(None, self.limit), output: self.bounded(collecting).await }),
            (_, Err(failure)) if is_confirmed || self.bounded(self.docker.has_started(self.id)).await? => Err(failure),
            (Err(unread), Ok(None)) => Err(unread),
            (Ok(_), Ok(None)) => Ok(Outcome::Missing),
            (_, Ok(Some(_)) | Err(_)) => Ok(Outcome::Retired),
        }
    }

    async fn overdue(&self, starting: impl Future<Output = Result<(), DockerError>>) -> Result<(), DockerError> {
        let Some(limit) = self.limit else {
            starting.await?;
            return pending().await;
        };
        let dispatched = Instant::now();
        let confirming = async {
            starting.await?;
            Ok::<_, DockerError>(match self.observe().await {
                Ok(Some(State::Running(elapsed))) => elapsed,
                Ok(Some(State::Created | State::Refused(_) | State::Ended(_)) | None) | Err(_) => None,
            })
        };
        let Ok(elapsed) = timeout(limit, confirming).await else { return Ok(()) };
        sleep(limit.saturating_sub(elapsed?.unwrap_or_else(|| dispatched.elapsed()))).await;
        Ok(())
    }

    async fn unanswered<Reading: Future<Output = Result<String, DockerError>>>(&self, reading: Pin<&mut MaybeDone<Reading>>) {
        reading.await;
        match self.bounded(self.observe()).await {
            Ok(Some(State::Refused(_) | State::Ended(_))) => (),
            Ok(None) => sleep(self.response_limit()).await,
            Ok(Some(State::Created | State::Running(_))) | Err(_) => pending().await,
        }
    }

    async fn expire<Exiting: Future<Output = Result<(Exit, Timestamp), DockerError>>>(
        &self,
        mut exiting: Pin<&mut MaybeDone<Exiting>>,
    ) -> (Result<Option<(Exit, Timestamp)>, DockerError>, Termination) {
        let mut terminating = pin!(self.terminate());
        let stopping = poll_fn(|cx| {
            _ = exiting.as_mut().poll(cx);
            terminating.as_mut().poll(cx)
        });
        match stopping.await {
            Ok(Stop::Recorded) => (Ok(None), Termination::Delayed),
            stop => {
                let termination = match &stop {
                    Ok(Stop::Killed) => Termination::Forced,
                    Ok(Stop::Gone | Stop::Recorded) | Err(_) => Termination::Delayed,
                };
                let ending = self.bounded(async {
                    exiting.as_mut().await;
                    exiting.as_mut().take_output().transpose()
                });
                (ending.await.map_err(|unread| stop.err().unwrap_or(unread)), termination)
            }
        }
    }

    async fn terminate(&self) -> Result<Stop, DockerError> {
        let mut pauses = pin!(pauses(Duration::from_secs(1)));
        loop {
            match self.bounded(self.docker.api().kill_container(self.id, None)).await {
                Err(refused) if refused.status() == Some(409) => match self.bounded(self.retire()).await? {
                    Some(State::Running(_)) => pauses.next().await.unwrap_or_default(),
                    Some(State::Ended(_)) => break Ok(Stop::Recorded),
                    Some(State::Created | State::Refused(_)) => break Err(refused),
                    None => break Ok(Stop::Gone),
                },
                Err(missing) if missing.status() == Some(404) => break Ok(Stop::Gone),
                killed => break killed.map(|()| Stop::Killed),
            }
        }
    }

    async fn recorded(&self, Ended { exit, at, ran }: Ended, termination: Termination, output: Option<Result<String, DockerError>>) -> Outcome {
        let output = match output {
            Some(Ok(output)) => Ok(output),
            lost => self.bounded(self.logs(false)).await.map_err(|failure| lost.and_then(Result::err).unwrap_or(failure)),
        };
        Outcome::Exited { exit, at, timed_out: termination.timed_out(ran, self.limit), output }
    }

    // --- [OBSERVATION]

    async fn observe(&self) -> Result<Option<State>, DockerError> { self.docker.container(self.id).await?.map(|held| State::read(self.id, held)).transpose() }

    async fn logs(&self, follow: bool) -> Result<String, DockerError> {
        let options = LogsOptions { follow, stdout: true, stderr: true, ..LogsOptions::default() };
        capture_logs(self.docker.api().logs(self.id, Some(options)), self.each_end).await
    }

    fn response_limit(&self) -> Duration { self.docker.request_timeout().unwrap_or(Limits { .. }.within) }

    async fn bounded<T, E: Into<DockerError>>(&self, work: impl Future<Output = Result<T, E>>) -> Result<T, DockerError> { within(self.response_limit(), self.id, work).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn supervise<E: From<DockerError>>(
        &self,
        container: &str,
        limit: Option<Duration>,
        each_end: NonZero<usize>,
        before_start: impl AsyncFnOnce() -> Result<Dispatch, E>,
    ) -> Result<Outcome, E> {
        let Some(held) = self.container(container).await? else { return Ok(Outcome::Missing) };
        let id = id_of(&held)?.to_owned();
        let command = Command { docker: self, id: &id, limit, each_end };
        Ok(match State::read(&id, held)? {
            State::Created | State::Refused(_) => command.dispatch(before_start).await?,
            State::Ended(ended) => command.recorded(ended, Termination::Timely, None).await,
            State::Running(_) => {
                let exiting = pin!(maybe_done(stamped(self.wait_once(&id, None))));
                Box::pin(command.follow(ready(Ok(())), exiting, command.logs(true))).await?
            }
        })
    }
}

async fn stamped(exiting: impl Future<Output = Result<Exit, DockerError>>) -> Result<(Exit, Timestamp), DockerError> { exiting.await.map(|exit| (exit, Timestamp::now())) }
