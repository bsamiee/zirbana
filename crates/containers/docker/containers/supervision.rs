use core::{future::ready, num::NonZero, pin::pin, time::Duration};
use std::sync::Arc;

use backon::{ExponentialBuilder, Retryable};
use bollard::query_parameters::{AttachContainerOptions, LogsOptions, WaitContainerOptions};
use futures::future::{FusedFuture, OptionFuture};
use futures::{FutureExt, StreamExt};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio::time::{Instant, timeout};
use tokio_util::task::AbortOnDropHandle;

use super::{Container, Exit, State};
use crate::client::{Docker, joined, pauses, within};
use crate::{errors::DockerError, output::capture};

// --- [TYPES] ---------------------------------------------------------------------------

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
        let (id, accepted) = (current.id.clone(), Arc::new(Notify::new()));
        let logs = |follow| self.api().logs(&id, Some(LogsOptions { follow, stdout: true, stderr: true, ..LogsOptions::default() })).boxed();
        let printing = match (current.started, current.exit()) {
            (None, _) => Some(self.attach(&id, AttachContainerOptions { stderr: true, ..AttachContainerOptions::default() }).await?.output),
            (Some(_), None) => Some(logs(true)),
            (Some(_), Some(_)) => None,
        };
        let reading = printing.map(|frames| AbortOnDropHandle::new(tokio::spawn(capture(frames, each_end))));
        let printed = async || {
            let bounded = reading.map(|reading| within(self.response_limit(), &id, reading.map(|read| joined(read).flatten())));
            match OptionFuture::from(bounded).await {
                Some(Ok(output)) => Ok(output),
                lost => within(self.response_limit(), &id, capture(logs(false), each_end)).await.map_err(|failure| lost.and_then(Result::err).unwrap_or(failure)),
            }
        };

        let subscriber = self.notify_on_headers(Arc::clone(&accepted));
        let condition = current.started.map_or("next-exit", |_| "not-running").to_owned();
        let mut exit = async { subscriber.wait_once(&id, Some(WaitContainerOptions { condition })).await.map(|exit| (exit, Timestamp::now())) }.boxed();
        let (dispatch, told) = match current.started {
            Some(_) => (None, None),
            None => tokio::select! {
                biased;
                told = &mut exit => match told {
                    Err(gone) if gone.status() == Some(404) => {
                        let has_started = within(self.response_limit(), &id, self.has_started(&id)).await?;
                        return Ok(if has_started { Outcome::Missing } else { Outcome::Retired });
                    }
                    told => (Some(Dispatch::Retire), Some(told?)),
                },
                () = accepted.notified() => (Some(before_start().await?), None),
            },
        };
        let exit = match told {
            Some(_) => ready(told).boxed(),
            None => exit.map(Result::ok).boxed(),
        };
        Ok(Box::pin(self.follow(current, limit, dispatch, exit.shared(), printed)).await?)
    }

    async fn follow(
        &self,
        mut current: Container,
        limit: Option<Duration>,
        dispatch: Option<Dispatch>,
        exit: impl Future<Output = Option<(Exit, Timestamp)>> + Clone,
        printed: impl AsyncFnOnce() -> Result<String, DockerError>,
    ) -> Result<Outcome, DockerError> {
        const TURN: Duration = Duration::from_secs(10);
        let (id, mut pauses) = (current.id.clone(), pin!(pauses(Duration::from_secs(1))));
        let mut starting = pin!(OptionFuture::from((dispatch == Some(Dispatch::Start)).then(|| self.api().start_container(&id, None))).fuse());
        let after = |ran: Duration| limit.and_then(|limit| Instant::now().checked_add(limit.saturating_sub(ran)));
        let until = |due: Option<Instant>| due.map_or(TURN, |due| due.saturating_duration_since(Instant::now()).min(TURN));
        let (mut due, mut timed, mut answer, mut was_killed, mut is_silent) = (after(Duration::ZERO), None, None, false, false);
        loop {
            let ran = current.ran();
            if current.started != timed && !until(due).is_zero() {
                (due, timed) = (after(ran.unwrap_or_default()), current.started);
            }
            let left = until(due);
            let acted = match current.state {
                State::Running | State::Paused | State::Restarting(_) if left.is_zero() =>
                    within(self.response_limit(), &id, self.api().kill_container(&id, None)).await.inspect(|()| was_killed = true),
                State::Running | State::Paused | State::Restarting(_) => {
                    if timeout(left, exit.clone()).await.is_ok() {
                        pauses.next().await;
                    }
                    Ok(())
                }
                State::Exited(exit) | State::Removing(exit) | State::Dead(exit) if current.started.is_some() => {
                    let timed_out = was_killed || ran.zip(limit).is_some_and(|(ran, limit)| ran >= limit);
                    break Ok(Outcome::Exited { exit, at: current.finished.unwrap_or_else(Timestamp::now), timed_out, output: printed().await });
                }
                _ if !(starting.is_terminated() || left.is_zero() && !is_silent && dispatch == Some(Dispatch::Start)) => {
                    let started = timeout(left, starting.as_mut()).await.ok().flatten();
                    answer = started.map(|started| started.map_err(DockerError::operation("start container", &id)));
                    Ok(())
                }
                State::Refused(reason) => break Ok(Outcome::Refused { reason }),
                State::Created | State::Exited(_) | State::Removing(_) | State::Dead(_) => match answer.take() {
                    Some(Err(failure)) => break Err(failure),
                    _ if left.is_zero() || dispatch == Some(Dispatch::Retire) => within(self.response_limit(), &id, self.remove_stopped(&id)).await,
                    _ => {
                        pauses.next().await;
                        Ok(())
                    }
                },
            };
            match acted {
                Ok(()) => (),
                Err(passing) if passing.is_disconnected() || matches!(passing.status(), Some(404 | 409)) => pauses.next().await.unwrap_or_default(),
                Err(failure) => break Err(failure),
            }

            let retries = ExponentialBuilder::default().with_jitter().without_max_times().with_total_delay(Some(self.response_limit()));
            let look = || within(TURN, &id, self.container(&id));
            let looked = look.retry(retries).when(DockerError::is_disconnected).await;
            is_silent = looked.as_ref().is_err_and(DockerError::is_disconnected) && current.started.is_none() && !(starting.is_terminated() || until(due).is_zero());
            if is_silent {
                continue;
            }
            let Some(latest) = looked? else {
                let has_started = current.started.is_some() || matches!(answer, Some(Ok(_)));
                break match (answer, timeout(TURN, exit).await.ok().flatten()) {
                    (Some(Err(refused)), _) if !has_started && refused.status().is_some() => Err(refused),
                    (_, None) => Ok(Outcome::Missing),
                    (_, Some((exit, at))) if has_started || exit.status != 0 || within(self.response_limit(), &id, self.has_started(&id)).await? =>
                        Ok(Outcome::Exited { exit, at, timed_out: was_killed || left.is_zero(), output: printed().await }),
                    (_, Some(_)) => Ok(Outcome::Retired),
                };
            };
            current = latest;
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_service_manager::supervision::Dispatch;
