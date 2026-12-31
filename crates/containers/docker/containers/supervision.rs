use core::{convert::identity, future::ready, num::NonZero, pin::pin, time::Duration};

use backon::Retryable;
use bollard::query_parameters::{AttachContainerOptions, LogsOptions};
use futures::future::OptionFuture;
use futures::{FutureExt, StreamExt, TryFutureExt, TryStreamExt};
use jiff::Timestamp;
use tokio::time::{Instant, timeout};
use tokio_util::task::AbortOnDropHandle;

use super::events::{Action, ContainerEvent};
use super::{Container, Exit, ExitCause, State};
use crate::client::{Docker, filters, joined, pauses, repeats, within};
use crate::{errors::DockerError, output::capture};

// --- [VALUES] --------------------------------------------------------------------------

const TURN: Duration = Duration::from_secs(10);

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn supervise<E: From<DockerError>>(
        &self,
        container: &str,
        limit: Option<Duration>,
        each_end: NonZero<usize>,
        before_start: impl AsyncFnOnce() -> Result<Dispatch, E>,
    ) -> Result<Outcome<Result<String, DockerError>>, E> {
        let Some(current) = self.container(container).await? else { return Ok(Outcome::Unknown) };
        let id = current.id.clone();
        let logs = |follow| self.api().logs(&id, Some(LogsOptions { follow, stdout: true, stderr: true, ..LogsOptions::default() })).boxed();
        let printing = match (current.started, current.exit()) {
            (None, _) => self.attach(&id, AttachContainerOptions { stderr: true, ..AttachContainerOptions::default() }).await.map(|attached| Some(attached.output)),
            (Some(_), None) => Ok(Some(logs(true))),
            (Some(_), Some(_)) => Ok(None),
        };
        let (reading, outcome) = match printing {
            Err(gone) if gone.status() == Some(404) => (None, self.vanished(&id).await?),
            printing => {
                let reading = printing?.map(|frames| AbortOnDropHandle::new(tokio::spawn(capture(frames, each_end))));
                let dispatch = match current.started {
                    None => Some(before_start().await?),
                    Some(_) => None,
                };
                (reading, Box::pin(self.followed(current, limit, dispatch)).await?)
            }
        };
        let Outcome::Exited { exit, at, output: () } = outcome else { return Ok(outcome.map(|()| Ok(String::new()), identity)) };
        let bounded = reading.map(|reading| within(self.response_limit(), &id, reading.map(|read| joined(read).flatten())));
        let output = match OptionFuture::from(bounded).await {
            Some(Ok(output)) => Ok(output),
            lost => within(self.response_limit(), &id, capture(logs(false), each_end)).await.map_err(|failure| lost.and_then(Result::err).unwrap_or(failure)),
        };
        Ok(Outcome::Exited { exit, at, output })
    }

    async fn followed(&self, current: Container, limit: Option<Duration>, dispatch: Option<Dispatch>) -> Result<Outcome, DockerError> {
        let (id, patience) = (current.id.clone(), Duration::from_secs(1));
        let look = || within(TURN, &id, self.container(&id));
        let left = |began: Instant| limit.map_or(TURN, |limit| limit.saturating_sub(began.elapsed()).min(TURN));
        let mut starting = pin!(self.api().start_container(&id, None).map_err(DockerError::operation("start container", &id)));
        let (mut pauses, mut looked) = (pin!(pauses(patience)), Ok(Some(current)));
        let (mut started, mut began, mut answer, mut was_killed) = (None, Instant::now(), None, false);
        loop {
            if let Ok(Some(container)) = &looked
                && container.started != started
            {
                let ran = container.started.and_then(|at| Duration::try_from(Timestamp::now().duration_since(at)).ok());
                began = ran.filter(|_| !left(began).is_zero()).and_then(|ran| Instant::now().checked_sub(ran)).unwrap_or(began);
                started = container.started;
            }
            let left = left(began);
            let is_starting = dispatch == Some(Dispatch::Start) && answer.is_none() && !left.is_zero() && looked.as_ref().err().is_none_or(DockerError::is_disconnected);
            let ended = |Exit { status, cause }: Exit, at: Timestamp| {
                let ran = started.and_then(|started| Duration::try_from(at.duration_since(started)).ok());
                let is_overdue = was_killed || limit.is_some_and(|limit| ran.map_or(left.is_zero(), |ran| ran >= limit));
                Outcome::Exited { exit: Exit { status, cause: (is_overdue && status != 0).then_some(ExitCause::TimeLimit).or(cause) }, at, output: () }
            };
            let acted = match looked {
                Ok(Some(running)) if running.is_active() && left.is_zero() => within(self.response_limit(), &id, self.api().kill_container(&id, None)).await.inspect(|()| was_killed = true),
                Ok(Some(running)) if running.is_active() => timeout(left, self.wait_once(&id, None)).await.map_or(Ok(()), |told| told.map(drop)),
                Ok(Some(Container { state: State::Exited(exit) | State::Removing(exit) | State::Dead(exit), finished, .. })) if started.is_some() =>
                    break Ok(ended(exit, finished.unwrap_or_else(Timestamp::now))),
                Ok(Some(_)) | Err(_) if is_starting => {
                    answer = timeout(left, starting.as_mut()).await.ok();
                    Ok(())
                }
                Ok(Some(Container { state: State::Refused(reason), .. })) => break Ok(Outcome::Refused(reason)),
                Ok(Some(_)) => match answer {
                    Some(Err(failure)) => break Err(failure),
                    Some(Ok(_)) | None => within(self.response_limit(), &id, self.remove_stopped(&id)).await,
                },
                Ok(None) => {
                    let refusal = answer.as_ref().and_then(|answer| answer.as_ref().err()?.answer()).filter(|(status, _)| matches!(status, 400 | 500));
                    break Ok(match (self.vanished(&id).await?, refusal) {
                        (Outcome::Exited { exit, at, output: () }, _) => ended(exit, at),
                        (_, Some((_, reason))) if started.is_none() => Outcome::Refused(reason.to_owned()),
                        (Outcome::Retired, _) if started.is_some() || matches!(answer, Some(Ok(_))) => Outcome::Unknown,
                        (told, _) => told,
                    });
                }
                Err(failure) => break Err(failure),
            };
            match acted {
                Ok(()) => (),
                Err(passing) if passing.is_disconnected() || matches!(passing.status(), Some(404 | 409)) => pauses.next().await.unwrap_or_default(),
                Err(failure) => break Err(failure),
            }
            looked = look.retry(repeats(patience).with_total_delay(Some(self.response_limit()))).when(DockerError::is_disconnected).await;
        }
    }

    pub(super) async fn vanished(&self, id: &str) -> Result<Outcome, DockerError> {
        let told = self.changes(filters("container", vec![id.to_owned()]), Timestamp::UNIX_EPOCH).try_filter_map(|ContainerEvent { action, at, .. }| {
            ready(Ok(match action {
                Action::Exited { exit, restarts: false } => Some(Outcome::Exited { exit, at, output: () }),
                action => (action == Action::Removed).then_some(Outcome::Retired),
            }))
        });
        let end = timeout(TURN, pin!(told).try_next()).await.unwrap_or(Ok(None));
        Ok(end?.unwrap_or(Outcome::Unknown))
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_service_manager::runs::{Dispatch, Outcome};
