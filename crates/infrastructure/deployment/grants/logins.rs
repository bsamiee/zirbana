use std::collections::BTreeSet;

use futures::future::join_all;
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use tokio::sync::OnceCell;
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana_placement::candidates::Candidates;
use zirbana_placement::services::{Hosting, Instance};
use zirbana_state::exchange::Task;

use crate::DeploymentError;
use crate::operator::Claimed;
use crate::services::postgres::ServerRequest;
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::services::{ServiceTarget, Settled, answered};
use crate::state::Snapshot;
use crate::state::grants::{Backends, Content};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Claimed<'_> {
    pub(super) async fn change_logins(&self, tasks: Vec<Task<Backends>>) -> Vec<Result<Task<Backends>, DeploymentError>> {
        let state = self.state();
        let (served, addressed): (Vec<_>, Vec<_>) = tasks.into_iter().partition_map(|task| match &task.server {
            Some(object) => Either::Left((object.instance.0.clone(), task)),
            None => Either::Right(task),
        });
        let is_running = |server: &Address| !state.is_stopped() || state.hosted_server(&server.child(Segment::Runtime)).is_some();
        let servers = served.into_iter().into_group_map().into_iter().map(|(instance, tasks)| (state.services.address(&instance), instance, tasks));
        let servers = servers.filter(|(server, ..)| self.claim.writes(server) && is_running(server));
        let placed = OnceCell::new();
        let settling = stream::iter(servers).map(async |(server, instance, tasks)| {
            let settled = Box::pin(self.change_logins_of(&state, &placed, &instance, tasks)).await;
            settled.unwrap_or_else(|error| vec![Err(error.at(server))])
        });
        let settled = settling.buffer_unordered(self.run.parallel.get()).collect::<Vec<_>>().await;
        settled.into_iter().flatten().chain(addressed.into_iter().map(Ok)).collect()
    }

    async fn change_logins_of(
        &self,
        state: &Snapshot,
        placed: &OnceCell<(Vec<Instance<Hosting<Candidates>>>, MessageExchange)>,
        instance: &Name,
        tasks: Vec<Task<Backends>>,
    ) -> Result<Vec<Result<Task<Backends>, DeploymentError>>, DeploymentError> {
        match tasks.iter().find_map(|task| Some(&task.server.as_ref()?.content)) {
            Some(Content::Database(_)) => {
                let reading = async || {
                    let instances = state.intent(self)?.resources.instances;
                    let exchange = MessageExchange::read(self, &instances, self.claim.into(), |_| true).await;
                    Ok::<_, DeploymentError>((instances, exchange))
                };
                let (instances, exchange) = placed.get_or_try_init(reading).await?;
                let shares = instances.iter().find(|source| source.name() == instance).map_or_default(|source| source.shares.as_slice());
                let leaving = tasks.into_iter().map(async |task| {
                    let ended = self.end_former_client(state, instance, &task).await;
                    answered(task, ended)
                });
                let (tasks, unended): (Vec<_>, Vec<_>) = join_all(leaving).await.into_iter().partition_result();
                let request = ServerRequest::retaining(state.services.stored(instance)?, state, exchange, shares);
                let lent = Box::pin(self.context().lend_databases(&request, tasks)).await?;
                Ok(lent.into_iter().chain(unended.into_iter().map(Err)).collect())
            }
            Some(Content::KeyValue | Content::Bucket(_)) => {
                let lending = async |target: ServiceTarget<'_>| target.settle(&[], state, BTreeSet::new(), &tasks).await;
                let Settled { mut refused, failures, .. } = self.serve(self.claim.into(), instance, lending).await?;
                DeploymentError::all(failures)?;
                let answers = tasks.into_iter().map(|task| {
                    let failure = task.credential.as_ref().and_then(|credential| refused.remove(credential.user()));
                    answered(task, failure.map_or(Ok(()), Err))
                });
                Ok(answers.collect())
            }
            None => Ok(Vec::new()),
        }
    }
}
