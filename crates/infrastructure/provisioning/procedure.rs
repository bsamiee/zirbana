use core::fmt::Display;
use core::time::Duration;
use std::error::Report;

use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep};

use crate::errors::{ChangeError, Fault, Pending, StepError};
use crate::execution::{Step, boxed};
use crate::record::{Awaited, Orders, Record};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Until {
    After(Duration),
    NextRun,
    Action,
}

impl From<Until> for Awaited {
    fn from(until: Until) -> Self {
        match until {
            Until::After(_) => Self::Time,
            Until::NextRun => Self::NextRun,
            Until::Action => Self::Action,
        }
    }
}

// --- [UNDOING]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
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
        let mut stage = self.receipt().cloned().map_or(Ok(first), |receipt| P::try_from(receipt).map_err(|_| self.refused(Fault::Stale)))?;
        let (mut performed, mut waiting) = (None, None);
        loop {
            if let Some(withdrawal) = self.withdrawal() {
                let asked = performed.take().unwrap_or_else(|| stage.clone());
                match undo(asked.clone(), Cause::Withdrawn(&withdrawal)) {
                    Undo::Stage(undoing) if undoing != asked => {
                        self.leave_stage();
                        stage = undoing;
                    }
                    Undo::Nothing => {
                        self.leave_stage();
                        return Ok(Err(self.end_rejected(&withdrawal).await?));
                    }
                    Undo::Stage(_) | Undo::Irreversible => (),
                }
            }
            match boxed(|| self.advance(&stage, &mut command)).await {
                Ok(Next::Stage(next)) => {
                    self.request.waiting = None;
                    (performed, stage, waiting) = (Some(stage), next, None);
                }
                Ok(Next::Wait { stage: next, until, reason }) => {
                    waiting = waiting.filter(|_| next == stage);
                    self.request.wait(&reason, until.into());
                    self.enter(&next).await?;
                    if self.request.withdrawal.is_none() {
                        self.wait(*waiting.get_or_insert_with(Instant::now), until, &reason).await?;
                    }
                    (performed, stage) = (None, next);
                }
                Ok(Next::Complete(outcome)) => return Ok(Ok(outcome)),
                Ok(Next::Undone { reason }) => return Ok(Err(self.end_rejected(&reason).await?)),
                Err(failure) => {
                    let is_undoable = failed.is_none() && self.is_undoable(&failure).await;
                    let withdrawal = is_undoable.then(|| self.withdrawal()).flatten();
                    let cause = withdrawal.as_ref().map_or(Cause::Failed(&failure), Cause::Withdrawn);
                    match is_undoable.then(|| undo(stage.clone(), cause)) {
                        Some(Undo::Stage(undoing)) if undoing != stage => {
                            self.leave_stage();
                            (stage, waiting, *failed) = (undoing, None, Some(failure));
                        }
                        Some(Undo::Nothing) => {
                            self.leave_stage();
                            let reason = Report::new(&failure).to_string();
                            *failed = Some(failure);
                            return Ok(Err(self.end_rejected(&reason).await?));
                        }
                        Some(Undo::Stage(_) | Undo::Irreversible) | None => return Err(failure),
                    }
                }
            }
        }
    }

    async fn advance<P: Stage<R>, Outcome>(&mut self, stage: &P, command: &mut impl AsyncFnMut(&mut Self, P) -> Result<Next<P, Outcome>, E>) -> Result<Next<P, Outcome>, E> {
        self.enter(stage).await?;
        self.restart_deadline();
        self.time_to_perform()?;
        #[cfg(feature = "suppliers")]
        self.calls.restart();
        let next = boxed(|| command(self, stage.clone())).await?;
        #[cfg(feature = "suppliers")]
        self.conclude_orders()?;
        Ok(next)
    }

    async fn enter<P: Stage<R>>(&mut self, stage: &P) -> Result<(), E> {
        let receipt: R::Receipt = stage.clone().into();
        if self.receipt().is_some_and(|former| *former != receipt) {
            self.request.orders = Orders::default();
        }
        Ok(self.submit(receipt).await?)
    }

    async fn wait(&mut self, began: Instant, until: Until, reason: &str) -> Result<(), ChangeError<R::Address>> {
        self.stop_deadline();
        self.time_to_wait()?;
        let after = match until {
            Until::After(after) if self.patience().is_none_or(|patience| began.elapsed().saturating_add(after) <= patience) => after,
            Until::After(_) | Until::NextRun | Until::Action => return Err(self.unfinished(Pending::Awaiting(reason.to_owned()))),
        };
        self.park(sleep(after), Some(reason), Some(after)).await
    }

    fn withdrawal(&mut self) -> Option<Withdrawal> { if self.has_open_order() { None } else { self.request.withdrawal.take() } }

    async fn is_undoable(&mut self, failure: &E) -> bool {
        self.restart_deadline();
        matches!(failure.pending(), None | Some(Pending::Expired)) && !failure.is_unrecorded() && !self.has_open_order() && self.time_to_wait().is_ok() && self.fence().await.is_ok()
    }

    fn leave_stage(&mut self) {
        self.request.waiting = None;
        #[cfg(feature = "suppliers")]
        self.record.abandoned.extend(self.request.leave());
    }

    async fn end_rejected(&mut self, reason: &impl Display) -> Result<ChangeError<R::Address>, ChangeError<R::Address>> {
        let reason = reason.to_string();
        self.write(|request| request.end(Err(reason.clone()))).await?;
        Ok(self.refused(Fault::Rejected(reason)))
    }
}

// --- [RECORDS]

impl<R: Resources> Record<R> {
    #[must_use]
    pub fn stage<P: Stage<R>>(&self) -> Option<P> { P::try_from(self.open()?.receipt.clone()?).ok() }

    pub fn revise<P: Stage<R>, E: From<Fault>>(&mut self, revision: impl FnOnce(P) -> Result<P, E>) -> Result<(), E> {
        let stage = self.stage::<P>().ok_or(Fault::Stale)?;
        let open = self.latest.as_mut().ok_or(Fault::Stale)?;
        let next = Some(<P as Into<R::Receipt>>::into(revision(stage)?));
        (open.receipt == next || open.orders.is_answered()).ok_or(Fault::Open)?;
        if open.receipt != next {
            (open.receipt, open.orders, open.waiting) = (next, Orders::default(), None);
        }
        Ok(())
    }

    pub fn withdraw<P: Stage<R>, E>(&mut self, reason: String, undo: impl FnOnce(P, Cause<'_, E>) -> Undo<P>) -> Result<(), Fault> {
        let (stage, withdrawal) = (self.stage::<P>().ok_or(Fault::Stale)?, Withdrawal::Requested(reason));
        match (undo(stage, Cause::Withdrawn(&withdrawal)), &mut self.latest) {
            (Undo::Stage(_) | Undo::Nothing, Some(open)) => open.withdrawal = Some(withdrawal),
            (Undo::Irreversible, _) => return Err(Fault::Irreversible),
            (Undo::Stage(_) | Undo::Nothing, None) => return Err(Fault::Stale),
        }
        Ok(())
    }
}
