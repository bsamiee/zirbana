use core::future::pending;
use core::num::NonZero;
use std::collections::BTreeMap;

use futures::FutureExt;
use futures::future::{BoxFuture, OptionFuture, join_all};
use serde_json::Value;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use zirbana::reference::Address;
use zirbana_docker::Docker;
use zirbana_provisioning::execution::{self, Event, Execution, Step};
use zirbana_provisioning::graph::Graph;
use zirbana_provisioning::outputs::Outputs;
use zirbana_service_manager::supervision::Stop;

use crate::DeploymentError;
use crate::host::Run;
use crate::host::progress::{Phase, Progress};
use crate::requests::Failure;
use crate::state::Claim;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Executor<'run> {
    pub run: &'run Run,
    pub claim: &'run Claim,
    pub limits: BTreeMap<Option<String>, NonZero<usize>> = BTreeMap::new(),
    pub settles: bool = false,
    pub drain: Option<CancellationToken> = None,
    pub lost: Option<BoxFuture<'run, DeploymentError>> = None,
    pub engines: &'run (dyn Fn() -> Vec<Docker> + Sync) = &Vec::new,
}

pub(crate) struct Executed {
    pub execution: Execution<Address, DeploymentError>,
    pub ended: Option<DeploymentError>,
}

impl Executor<'_> {
    pub(crate) async fn execute(self, graph: Graph<Address, Value>, perform: impl AsyncFn(&mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError>) -> Executed {
        let Self { run, claim, limits, settles, drain, lost, engines } = self;
        let (superseded, stop) = (drain.unwrap_or_default(), CancellationToken::new());
        let (drain, nothing) = (superseded.child_token(), BTreeMap::new());
        let events = |address: &Address, event: Event<'_, Address, DeploymentError>| {
            matches!(event, Event::Failed(failure) if failure.is_superseded()).then(|| stop.cancel());
            let event = match event {
                Event::Withheld { .. } if superseded.is_cancelled() => Event::Withheld { needs: &nothing },
                event => event,
            };
            run.progressed(Progress::Change { address: address.clone(), phase: event.into() });
        };
        let scheduling = execution::Run { limit: run.parallel, stop: stop.clone(), drain: Some(drain.clone()), limits, records: Some(claim), release: claim.begun(), events: Some(&events), settles };
        let mut executing = Box::pin(async {
            let performing = graph.execute(&scheduling, async |step, _| match stop.run_until_cancelled(Box::pin(perform(step))).await {
                Some(performed) => performed,
                None => step.bounded(pending()).await?,
            });
            let (execution, reached) = (performing.await, engines());
            drop(stop.run_until_cancelled(timeout(<Stop>::GRACE, join_all(reached.iter().map(Docker::finished)))).await);
            join_all(reached.iter().map(Docker::shutdown)).await;
            execution
        });
        let mut lost = OptionFuture::from(lost).fuse();
        let ended = tokio::select! {
            biased;
            () = stop.cancelled() => None,
            Some(failure) = &mut lost => {
                stop.cancel();
                Some(failure)
            }
            cancel = run.interrupted() => {
                drain.cancel();
                Some(run.ended(cancel))
            }
            execution = &mut executing => return Executed { execution, ended: None },
        };
        let hurried = async {
            tokio::select! {
                _ = timeout(<Stop>::GRACE, run.signalled()) => (),
                Some(_) = &mut lost => (),
            }
        };
        let execution = tokio::select! {
            biased;
            execution = &mut executing => execution,
            () = hurried => {
                stop.cancel();
                executing.await
            }
        };
        let is_complete = execution.failed.is_empty() && execution.withheld.is_empty();
        Executed { execution, ended: ended.filter(|_| !is_complete) }
    }
}

impl Executed {
    pub(crate) fn uninterrupted(self) -> Result<Execution<Address, DeploymentError>, DeploymentError> { self.ended.map_or(Ok(self.execution), Err) }

    pub(crate) fn completed(self) -> Result<BTreeMap<Address, Outputs>, DeploymentError> {
        let Execution { completed, failed, .. } = self.uninterrupted()?;
        DeploymentError::all(failed.into_iter().map(|(address, error)| error.at(address))).map(|()| completed)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl From<Event<'_, Address, DeploymentError>> for Phase {
    fn from(event: Event<'_, Address, DeploymentError>) -> Self {
        match event {
            Event::Started { request, resumed } => Self::Started { request, resumed },
            Event::Waiting { needs, retry_in } => Self::Waiting { needs: needs.into_iter().map(|(address, wait)| (address.clone().into(), wait)).collect(), retry_in },
            Event::Submitted { object } => Self::Submitted { object: object.map(str::to_owned) },
            Event::Completed => Self::Completed,
            Event::Failed(failure) => Self::Failed { failure: Failure::new(failure, None, None) },
            Event::Withheld { needs } => Self::Withheld { needs: needs.iter().map(|(address, wait)| (address.clone().into(), wait.clone())).collect() },
        }
    }
}
