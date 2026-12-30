use std::collections::BTreeMap;

use futures::future::join_all;
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use tokio::sync::OnceCell;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana_placement::candidates::Candidates;
use zirbana_placement::services::{Hosting, Instance};
use zirbana_state::exchange::Task;

use crate::DeploymentError;
use crate::definition::target::placement;
use crate::host::Run;
use crate::operator::Operator;
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::services::{object_storage, postgres, valkey};
use crate::state::grants::{Backends, Content};
use crate::state::{Claim, Snapshot};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn perform(run: &Run, operator: &Operator<'_>, named: &Environment, claim: &Claim, tasks: Vec<Task<Backends>>) -> (Vec<Task<Backends>>, Vec<(Address, DeploymentError)>) {
    let state = claim.state();
    let (served, addressed): (Vec<_>, Vec<_>) = tasks.into_iter().partition_map(|task| match &task.server {
        Some(object) => Either::Left((object.instance.0.clone(), task)),
        None => Either::Right(task),
    });
    let is_running = |server: &Address| !state.is_stopped() || state.hosted_server(&server.child(Segment::Runtime)).is_some();
    let servers = served.into_iter().into_group_map().into_iter().map(|(instance, tasks)| (state.services.address(&instance), instance, tasks));
    let servers = servers.filter(|(server, ..)| claim.writes(server) && is_running(server));
    let placed = OnceCell::new();
    let settling = stream::iter(servers).map(async |(server, instance, tasks)| {
        let settled = Box::pin(settle(run, operator, named, (&state, claim), &placed, (&instance, tasks))).await;
        settled.unwrap_or_else(|error| vec![Err((server, error))])
    });
    let (settled, failures): (Vec<_>, Vec<_>) = settling.buffer_unordered(run.parallel.get()).collect::<Vec<_>>().await.into_iter().flatten().partition_result();
    (settled.into_iter().chain(addressed).collect(), failures)
}

async fn settle(
    run: &Run,
    operator: &Operator<'_>,
    named: &Environment,
    (state, claim): (&Snapshot, &Claim),
    placed: &OnceCell<(Vec<Instance<Hosting<Candidates>>>, MessageExchange)>,
    (instance, tasks): (&Name, Vec<Task<Backends>>),
) -> Result<Vec<Result<Task<Backends>, (Address, DeploymentError)>>, DeploymentError> {
    match tasks.iter().find_map(|task| Some(&task.server.as_ref()?.content)) {
        Some(Content::Database(_)) => {
            let reading = async || {
                let instances = placement(operator.document, named, &state.native())?.resources.instances;
                let exchange = MessageExchange::read(operator, run, &instances, (state, claim.into()), |_| true).await;
                Ok::<_, DeploymentError>((instances, exchange))
            };
            let (instances, exchange) = placed.get_or_try_init(reading).await?;
            let shares = instances.iter().find(|source| source.name() == instance).map_or_default(|source| source.shares.as_slice());
            let leaving = tasks.into_iter().map(async |task| match operator.end_former_client(run, (state, claim), instance, &task).await {
                Ok(()) => Ok(task),
                Err(failure) => Err((task.object, failure)),
            });
            let (tasks, unended): (Vec<_>, Vec<_>) = join_all(leaving).await.into_iter().partition_result();
            let queues = exchange.server(instance);
            let lent = operator.administer(run, claim.into(), instance, async |server| Box::pin(postgres::lend(operator, &server, (state, claim), (instance, shares), tasks, queues)).await).await?;
            Ok(lent.into_iter().chain(unended.into_iter().map(Err)).collect())
        }
        Some(Content::KeyValue) => Ok(answered(operator.serve(run, claim.into(), instance, async |target| valkey::lend(target, &tasks).await).await?, tasks)),
        Some(Content::Bucket(_)) => Ok(answered(operator.serve(run, claim.into(), instance, async |target| object_storage::lend(target, &tasks).await).await?, tasks)),
        None => Ok(Vec::new()),
    }
}

fn answered(mut refused: BTreeMap<String, DeploymentError>, tasks: Vec<Task<Backends>>) -> Vec<Result<Task<Backends>, (Address, DeploymentError)>> {
    let answers = tasks.into_iter().map(|task| match task.credential.as_ref().and_then(|credential| refused.remove(credential.user())) {
        Some(failure) => Err((task.object, failure)),
        None => Ok(task),
    });
    answers.collect()
}
