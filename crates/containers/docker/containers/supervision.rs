use core::future::{pending, poll_fn, ready};
use core::pin::{Pin, pin};
use core::{num::NonZero, time::Duration};
use std::sync::Arc;

use bollard::query_parameters::{AttachContainerOptions, LogsOptions, WaitContainerOptions};
use futures::future::{FusedFuture, MaybeDone, maybe_done};
use futures::{FutureExt, StreamExt};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio::time::{Instant, sleep, timeout};

use super::{Container, Exit, State};
use crate::client::{Docker, pauses, within};
use crate::{errors::DockerError, output::capture};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dispatch {
    Start,
    Retire,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Outcome<E = DockerError> {
    Exited { exit: Exit, at: Timestamp, timed_out: bool, output: Result<String, E> },
    Refused { reason: String },
    Retired,
    Missing,
}

impl<E> Outcome<E> {
    pub fn map_output<F>(self, unread: impl FnOnce(E) -> F) -> Outcome<F> {
        match self {
            Self::Exited { exit, at, timed_out, output } => Outcome::Exited { exit, at, timed_out, output: output.map_err(unread) },
            Self::Refused { reason } => Outcome::Refused { reason },
            Self::Retired => Outcome::Retired,
            Self::Missing => Outcome::Missing,
        }
    }
}

struct Ended {
    exit: Exit,
    at: Timestamp,
    ran: Option<Duration>,
}

enum Phase {
    Created,
    Refused(String),
    Running(Option<Duration>),
    Ended(Ended),
}

impl From<Container> for Phase {
    fn from(Container { state, started, finished, .. }: Container) -> Self {
        let ran = |until: Timestamp| Duration::try_from(until.duration_since(started?)).ok();
        match state {
            State::Refused(reason) => Self::Refused(reason),
            State::Running | State::Paused | State::Restarting(_) => Self::Running(ran(Timestamp::now())),
            State::Exited(exit) => Self::Ended(Ended { exit, at: finished.unwrap_or_else(Timestamp::now), ran: finished.and_then(ran) }),
            State::Removing(exit) | State::Dead(exit) if started.is_some() => Self::Ended(Ended { exit, at: finished.unwrap_or_else(Timestamp::now), ran: finished.and_then(ran) }),
            State::Created | State::Removing(_) | State::Dead(_) => Self::Created,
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
        let reading = capture(output, self.each_end);
        let retired = match dispatch {
            Dispatch::Start => return Ok(Box::pin(self.follow(self.start(), exiting, reading)).await?),
            Dispatch::Retire => self.retire().await?,
        };
        Ok(match retired {
            Some(Phase::Refused(reason)) => Outcome::Refused { reason },
            Some(Phase::Running(_) | Phase::Ended(_)) => Box::pin(self.follow(ready(Ok(())), exiting, reading)).await?,
            Some(Phase::Created) | None => Box::pin(self.follow(pending(), exiting, reading)).await?,
        })
    }

    async fn start(&self) -> Result<(), DockerError> {
        let Err(refused) = self.docker.api().start_container(self.id, None).await else { return Ok(()) };
        let failure = DockerError::operation("start container", self.id)(refused);
        match (failure.status(), self.observe().await) {
            (_, Ok(Some(Phase::Running(_) | Phase::Ended(_)))) => Ok(()),
            (None, Ok(None) | Err(_)) => match self.limit {
                Some(_) => pending().await,
                None => matches!(self.bounded(self.docker.has_started(self.id)).await, Ok(true)).ok_or(failure),
            },
            (_, Ok(Some(Phase::Created | Phase::Refused(_)) | None) | Err(_)) => Err(failure),
        }
    }

    async fn retire(&self) -> Result<Option<Phase>, DockerError> {
        match self.observe().await? {
            Some(Phase::Created) => match self.docker.remove_stopped(self.id).await {
                Err(conflict) if conflict.status() == Some(409) => match self.observe().await? {
                    Some(Phase::Created) => Err(conflict),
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
            (Ok(Some(Phase::Refused(reason))), _) => Ok(Outcome::Refused { reason }),
            (Ok(Some(Phase::Ended(ended))), _) => Ok(self.recorded(ended, termination, Some(self.bounded(collecting).await)).await),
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
                Ok(Some(Phase::Running(elapsed))) => elapsed,
                Ok(Some(Phase::Created | Phase::Refused(_) | Phase::Ended(_)) | None) | Err(_) => None,
            })
        };
        let Ok(elapsed) = timeout(limit, confirming).await else { return Ok(()) };
        sleep(limit.saturating_sub(elapsed?.unwrap_or_else(|| dispatched.elapsed()))).await;
        Ok(())
    }

    async fn unanswered<Reading: Future<Output = Result<String, DockerError>>>(&self, reading: Pin<&mut MaybeDone<Reading>>) {
        reading.await;
        match self.bounded(self.observe()).await {
            Ok(Some(Phase::Refused(_) | Phase::Ended(_))) => (),
            Ok(None) => sleep(self.docker.response_limit()).await,
            Ok(Some(Phase::Created | Phase::Running(_))) | Err(_) => pending().await,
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
                    Some(Phase::Running(_)) => pauses.next().await.unwrap_or_default(),
                    Some(Phase::Ended(_)) => break Ok(Stop::Recorded),
                    Some(Phase::Created | Phase::Refused(_)) => break Err(refused),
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

    async fn observe(&self) -> Result<Option<Phase>, DockerError> { Ok(self.docker.container(self.id).await?.map(Phase::from)) }

    async fn logs(&self, follow: bool) -> Result<String, DockerError> {
        let options = LogsOptions { follow, stdout: true, stderr: true, ..LogsOptions::default() };
        capture(self.docker.api().logs(self.id, Some(options)), self.each_end).await
    }

    async fn bounded<T, E: Into<DockerError>>(&self, work: impl Future<Output = Result<T, E>>) -> Result<T, DockerError> { within(self.docker.response_limit(), self.id, work).await }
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
        let Some(current) = self.container(container).await? else { return Ok(Outcome::Missing) };
        let id = current.id.clone();
        let command = Command { docker: self, id: &id, limit, each_end };
        Ok(match Phase::from(current) {
            Phase::Created | Phase::Refused(_) => command.dispatch(before_start).await?,
            Phase::Ended(ended) => command.recorded(ended, Termination::Timely, None).await,
            Phase::Running(_) => {
                let exiting = pin!(maybe_done(stamped(self.wait_once(&id, None))));
                Box::pin(command.follow(ready(Ok(())), exiting, command.logs(true))).await?
            }
        })
    }
}

async fn stamped(exiting: impl Future<Output = Result<Exit, DockerError>>) -> Result<(Exit, Timestamp), DockerError> { exiting.await.map(|exit| (exit, Timestamp::now())) }
