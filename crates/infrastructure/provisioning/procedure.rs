use core::error::Error;
use core::fmt::{self, Display};
use core::time::Duration;
use std::error::Report;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::errors::{ChangeError, Fault, Pending, StepError};
use crate::execution::{Step, boxed, deadline};
use crate::record::Record;
use crate::resources::{Recordable, Resources};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STAGES]

pub trait Stage<R: Resources>: Into<R::Receipt> + Recordable + TryFrom<R::Receipt> {}

impl<R: Resources, P: Into<R::Receipt> + Recordable + TryFrom<R::Receipt>> Stage<R> for P {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next<P, Outcome> {
    Stage(P),
    Wait { stage: P, until: Until, reason: String },
    Complete(Outcome),
    Undone { reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::EnumDiscriminants)]
#[strum_discriminants(name(Awaited), derive(Serialize, Deserialize, JsonSchema), serde(rename_all = "camelCase"))]
pub enum Until {
    #[strum_discriminants(serde(rename = "time"))]
    After(Duration),
    NextRun,
    Action,
}

// --- [OBSTACLES]

#[derive(Debug, Clone, PartialEq, Eq, derive_more::From)]
pub enum Obstacle<E> {
    #[from(ignore)]
    Wait {
        until: Until,
        reason: String,
    },
    Failure(E),
}

impl<E> Obstacle<E> {
    pub fn wait(until: Until, reason: impl Display) -> Self { Self::Wait { until, reason: reason.to_string() } }

    pub fn at<P, Outcome>(self, stage: P) -> Result<Next<P, Outcome>, E> {
        match self {
            Self::Wait { until, reason } => Ok(Next::Wait { stage, until, reason }),
            Self::Failure(failure) => Err(failure),
        }
    }
}

// --- [UNDOING]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Withdrawal {
    #[display("a newer change takes its place")]
    Superseded,
    #[display("{_0}")]
    Requested(String),
}

#[derive(Debug)]
pub enum Cause<'cause, E> {
    Failed(&'cause E),
    Withdrawn(&'cause Withdrawal),
}

impl<E> Clone for Cause<'_, E> {
    fn clone(&self) -> Self { *self }
}

impl<E> Copy for Cause<'_, E> {}

impl<E: Error> Display for Cause<'_, E> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Failed(failure) => Report::new(*failure).fmt(out),
            Self::Withdrawn(withdrawal) => withdrawal.fmt(out),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Undo<P> {
    Stage(P),
    Nothing,
    Irreversible,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [EXECUTION]

impl<R: Resources, E: StepError<R::Address>> Step<'_, R, E> {
    pub async fn proceed<P: Stage<R>, Outcome>(
        &mut self,
        first: P,
        command: impl AsyncFnMut(&mut Self, P) -> Result<Next<P, Outcome>, E>,
        undo: impl FnMut(P, Cause<'_, E>) -> Undo<P>,
    ) -> Result<Outcome, E> {
        let mut failed = None;
        match (boxed(|| self.follow(first, command, undo, &mut failed)).await, failed) {
            (Ok(Ok(outcome)), _) => Ok(outcome),
            (Ok(Err(rejection)), failed) => Err(failed.unwrap_or_else(|| rejection.into())),
            (Err(failure), Some(failed)) => Err(failed.with_cleanup(failure)),
            (Err(failure), None) => Err(failure),
        }
    }

    async fn follow<P: Stage<R>, Outcome>(
        &mut self,
        first: P,
        mut command: impl AsyncFnMut(&mut Self, P) -> Result<Next<P, Outcome>, E>,
        mut undo: impl FnMut(P, Cause<'_, E>) -> Undo<P>,
        failed: &mut Option<E>,
    ) -> Result<Result<Outcome, ChangeError<R::Address>>, E> {
        let mut stage = self.request.receipt.clone().map_or(Ok(first), |receipt| P::try_from(receipt).map_err(|_| self.refused(Fault::Stale)))?;
        let (mut performed, mut waiting, mut failure) = (None, None, None);
        loop {
            let (asked, withdrawal) = (performed.take().unwrap_or_else(|| stage.clone()), self.withdrawal());
            let cause = withdrawal.as_ref().map(Cause::Withdrawn).or(failure.as_ref().map(Cause::Failed));
            let undoing = cause.and_then(|cause| match undo(asked.clone(), cause) {
                Undo::Stage(undoing) if undoing != asked => Some(Ok(undoing)),
                Undo::Nothing => Some(Err(cause.to_string())),
                Undo::Stage(_) | Undo::Irreversible => None,
            });
            match (undoing, failure.take()) {
                (Some(undoing), failure) => {
                    self.request.wait(None);
                    self.record.abandoned.extend(self.request.leave());
                    *failed = failed.take().or(failure);
                    match undoing {
                        Ok(undoing) => (stage, waiting) = (undoing, None),
                        Err(reason) => return Ok(Err(self.reject(reason).await?)),
                    }
                }
                (None, Some(failure)) => return Err(failure),
                (None, None) => (),
            }
            match boxed(|| self.advance(&stage, &mut command)).await {
                Ok(Next::Stage(next)) => {
                    self.request.wait(None);
                    (performed, stage, waiting) = (Some(stage), next, None);
                }
                Ok(Next::Wait { stage: next, until, reason }) => {
                    waiting = waiting.filter(|_| next == stage);
                    self.request.wait(Some((reason.as_str(), until.into())));
                    self.enter(&next).await?;
                    if self.request.withdrawal().is_none() {
                        self.wait(*waiting.get_or_insert_with(Instant::now), until, &reason).await?;
                    }
                    stage = next;
                }
                Ok(Next::Complete(outcome)) => return Ok(Ok(outcome)),
                Ok(Next::Undone { reason }) => return Ok(Err(self.reject(reason).await?)),
                Err(refused) if failed.is_some() => return Err(refused),
                Err(refused) => failure = Some(self.undoable(refused).await?),
            }
        }
    }

    async fn advance<P: Stage<R>, Outcome>(&mut self, stage: &P, command: &mut impl AsyncFnMut(&mut Self, P) -> Result<Next<P, Outcome>, E>) -> Result<Next<P, Outcome>, E> {
        self.enter(stage).await?;
        self.deadline = deadline(self.change);
        if self.request.has_open_order() { self.time_to_answer() } else { self.time_to_wait() }?;
        #[cfg(feature = "suppliers")]
        self.begin_orders();
        let next = boxed(|| command(self, stage.clone())).await?;
        #[cfg(feature = "suppliers")]
        self.conclude_orders()?;
        Ok(next)
    }

    pub async fn enter<P: Stage<R>>(&mut self, stage: &P) -> Result<(), ChangeError<R::Address>> {
        let receipt: R::Receipt = stage.clone().into();
        if self.request.receipt.as_ref().is_some_and(|former| *former != receipt) {
            (!self.request.has_open_order()).ok_or_else(|| self.refused(Fault::Open))?;
            self.request.orders = Vec::new();
        }
        self.submit(receipt).await
    }

    async fn wait(&mut self, began: Instant, until: Until, reason: &str) -> Result<(), ChangeError<R::Address>> {
        self.deadline = None;
        self.time_to_wait()?;
        let after = match until {
            Until::After(after) if self.patience.is_none_or(|patience| began.elapsed().saturating_add(after) <= patience) => after,
            Until::After(_) | Until::NextRun | Until::Action => return Err(self.unfinished(Pending::Awaiting(reason.to_owned()))),
        };
        self.pause(after, reason).await
    }

    fn withdrawal(&mut self) -> Option<Withdrawal> { if self.request.has_open_order() { None } else { self.request.state.try_as_open_mut()?.withdrawal.take() } }

    async fn undoable(&mut self, failure: E) -> Result<E, E> {
        self.deadline = deadline(self.change);
        let is_over = matches!(failure.pending(), None | Some(Pending::Expired)) && !failure.is_unrecorded() && !self.request.has_open_order();
        if is_over && self.time_to_wait().is_ok() && self.fence().await.is_ok() { Ok(failure) } else { Err(failure) }
    }
}

// --- [RECORDS]

impl<R: Resources> Record<R> {
    pub fn stage<P: Stage<R>>(&self) -> Option<P> { P::try_from(self.open()?.receipt.clone()?).ok() }

    pub fn revise<P: Stage<R>, E: From<Fault>>(&mut self, revision: impl FnOnce(P) -> Result<P, E>) -> Result<(), E> {
        let stage = self.stage::<P>().ok_or(Fault::Stale)?;
        let next = Some(<P as Into<R::Receipt>>::into(revision(stage)?));
        let Some(open) = self.open_mut().filter(|open| open.receipt != next) else { return Ok(()) };
        (!open.has_open_order()).ok_or(Fault::Open)?;
        (open.receipt, open.orders) = (next, Vec::new());
        open.wait(None);
        Ok(())
    }

    pub fn withdraw<P: Stage<R>, E>(&mut self, reason: String, undo: impl FnOnce(P, Cause<'_, E>) -> Undo<P>) -> Result<(), Fault> {
        if self.open().is_some_and(|open| !open.is_sent()) {
            self.reject(reason);
            return Ok(());
        }
        let (stage, withdrawal) = (self.stage::<P>().ok_or(Fault::Stale)?, Withdrawal::Requested(reason));
        let undoing = undo(stage, Cause::Withdrawn(&withdrawal));
        (!matches!(undoing, Undo::Irreversible)).ok_or(Fault::Irreversible)?;
        self.open_mut().and_then(|open| open.state.try_as_open_mut()).map(|open| open.withdrawal = Some(withdrawal)).ok_or(Fault::Stale)
    }
}
