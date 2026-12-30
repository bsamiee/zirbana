use core::{num::NonZero, pin::pin, time::Duration};
use std::{collections::BTreeSet, sync::Arc};

use futures::FutureExt;
use proptest::{prelude::prop_assert_eq, property_test};
use rstest::rstest;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::{Instant, sleep, sleep_until};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_accounts::{Idempotency, ObjectReference, Observation, Owner};
use zirbana_faults::{Fault, Pause, Schedule, SweepError, Unreached, block_on_paused, sweep};
use zirbana_provisioning::errors::{self, ChangeError, Failure};
use zirbana_provisioning::execution::{Execution, Run, Unfinished};
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;
use zirbana_provisioning::resources::Resources;
use zirbana_state::{Partition, Scope, StateFailure};
use zirbana_state_tests::{Memory, holder, over};

use crate::servers::{Server, Servers, Update};
use crate::{TestError, TestResources, change};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct Fleet;

impl Resources for Fleet {
    type Address = String;
    type Work = Stage;
    type Outputs = Option<ObjectReference>;
    type Supplied = ObjectReference;

    fn supplied(outputs: &Outputs<Self>) -> Option<ObjectReference> { outputs.values.clone() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
enum Stage {
    Create,
    Resize,
    Remove,
}

impl Stage {
    async fn plan(self, environment: &Partition) -> Result<Graph<Fleet>, TestError> {
        let state = environment.inspect::<String, Record<Fleet>>().await?.state;
        let action = match self {
            Self::Create => Action::Create,
            Self::Resize => Action::Update,
            Self::Remove => Action::Remove,
        };
        let resource = |address: String| Change::<Fleet> { basis: state.get(&address).and_then(Record::basis), scope: Some("account".to_owned()), ..change(address, action, self) };
        let disk = resource("disk".to_owned());
        let inputs = (self != Self::Remove).then(|| disk.address.clone()).into_iter().collect();
        Ok(Graph::new([Change { inputs, ..resource("server".to_owned()) }, disk], state.iter())?)
    }

    fn expected_servers(self) -> Vec<Server> {
        match self {
            Self::Create => vec![Server::new(1); 2],
            Self::Resize => vec![Server::new(2); 2],
            Self::Remove => Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Order {
    Adopt,
    Release,
    Repeat,
}

#[derive(Default)]
struct Signals {
    stop: CancellationToken,
    drain: CancellationToken,
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn run(environment: &Partition, servers: &Servers, graph: &Graph<Fleet>, signals: &Signals) -> Result<Execution<Fleet, TestError>, StateFailure> {
    let claim = environment.claim::<String, Record<Fleet>>(Scope::everything(), &holder("ann")).await?;
    let run = Run { limit: NonZero::<usize>::MIN, stop: signals.stop.clone(), drain: Some(signals.drain.clone()), records: Some(&claim), .. };
    let execution = graph.clone().execute(&run, async |step| {
        let current = step.current().and_then(|outputs| outputs.values.clone());
        match (step.change.work, current) {
            (Stage::Create, _) => {
                let (server, _) = step.create(servers, 1).await?;
                Ok(Outputs::new(server))
            }
            (Stage::Resize, Some(recorded)) => {
                for update in [Update::Stop, Update::Resize(2), Update::Start] {
                    step.change(servers, &recorded, update, None).await?;
                }
                Ok(Outputs::new(recorded))
            }
            (Stage::Remove, Some(recorded)) => step.remove(servers, &recorded).await.map(|()| Outputs::default()).map_err(TestError::from),
            (Stage::Resize | Stage::Remove, None) => Err(TestError::Fixture),
        }
    });
    let result = execution.await;
    claim.release().await?;
    Ok(result)
}

async fn recover(environment: &Partition, servers: &Servers, graph: &Graph<Fleet>) -> Result<(), TestError> {
    let running = Signals::default();
    let initial = run(environment, servers, graph, &running).await?;
    let mut unresolved = initial
        .unfinished
        .values()
        .filter_map(|unfinished| match unfinished {
            Unfinished::Failed(TestError::Supplier(Failure::Change(ChangeError { address, request: Some(request), fault: errors::Fault::Unresolved(_) }))) => Some((address, *request)),
            _ => None,
        })
        .peekable();
    let result = if unresolved.peek().is_some() {
        assert_eq!(servers.idempotency, Idempotency::None, "repeatable requests require no operator decision");
        let claim = environment.claim::<String, Record<Fleet>>(Scope::everything(), &holder("eve")).await?;
        for (address, request) in unresolved {
            assert!(servers.objects().iter().all(|found| !found.is_owned_by(request)), "the supplier shows the server of request {request}");
            let mut record = claim.state().get(address).cloned().unwrap_or_default();
            record.abandon(request, "the supplier holds no server of it".to_owned()).map_err(|fault| TestError::Change(ChangeError { address: address.clone(), request: Some(request), fault }))?;
            claim.set(address.clone(), Some(record)).await?;
        }
        claim.release().await?;
        run(environment, servers, graph, &running).await?
    } else {
        initial
    };
    assert!(result.unfinished.is_empty(), "recovery failed: {result:?}");
    let snapshot = async || Ok::<_, TestError>((servers.sent().len(), environment.inspect::<String, Record<Fleet>>().await?.state.basis()?));
    let before = snapshot().await?;
    let idempotency = run(environment, servers, graph, &running).await?;
    assert_eq!((idempotency.completed.len(), &snapshot().await?), (2, &before), "replaying the graph must preserve requests and records");
    check_records(environment).await?;
    assert_eq!(snapshot().await?, before, "unchanged resources require no writes");
    Ok(())
}

async fn check_records(environment: &Partition) -> Result<(), TestError> {
    let claim = environment.claim::<String, Record<Fleet>>(Scope::everything(), &holder("ann")).await?;
    let state = claim.state();
    let changes = state.iter().filter_map(|(address, record)| {
        let request = record.current.as_ref()?;
        Some(Change {
            action: Action::Check,
            basis: Some(request.id),
            dependencies: request.dependencies.iter().map(|need| (need.clone(), BTreeSet::new())).collect(),
            ..request.resumed(address.clone())
        })
    });
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&claim), .. };
    let execution = Graph::new(changes, state.iter())?.execute(&run, async |step| step.current().cloned().ok_or(TestError::Fixture)).await;
    assert!(execution.unfinished.is_empty(), "{execution:?}");
    Ok(claim.release().await?)
}

async fn prepare(stage: Stage, idempotency: Idempotency) -> Result<(Memory, Servers), TestError> {
    let (memory, servers) = (Memory::default(), Servers::new(idempotency));
    let environment = over(memory.clone());
    for earlier in [Stage::Create, Stage::Resize].into_iter().filter(|earlier| *earlier < stage) {
        recover(&environment, &servers, &earlier.plan(&environment).await?).await?;
    }
    Ok((memory, servers))
}

fn observed(servers: &Servers) -> Vec<Server> { servers.objects().into_iter().map(|found| found.observed).collect() }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test(start_paused = true)]
async fn interrupted_changes_recover_without_duplicate_servers(
    #[values(Stage::Create, Stage::Resize, Stage::Remove)] stage: Stage,
    #[values(Idempotency::Name, Idempotency::None)] idempotency: Idempotency,
    #[values(Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault,
) -> Result<(), SweepError<TestError>> {
    sweep(fault, 1, async |point| {
        let (memory, servers) = prepare(stage, idempotency).await?;
        let environment = over(memory.clone());
        let graph = stage.plan(&environment).await?;
        drop(point.run(run(&over(memory.behind(point)), &servers.behind(point), &graph, &Signals::default())).await);
        sleep(environment.lease * 2).await;
        recover(&environment, &servers, &graph).await?;
        assert_eq!(observed(&servers), stage.expected_servers(), "{point}");
        Ok(())
    })
    .await
    .map(drop)
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn cancellation_stops_submissions_and_records_late_replies(#[values(Stage::Create, Stage::Resize, Stage::Remove)] stage: Stage) -> Result<(), TestError> {
    for seconds in 0.. {
        let (memory, servers) = prepare(stage, Idempotency::None).await?;
        let (environment, slow) = (over(memory), servers.delayed(Duration::from_secs(2), Duration::from_secs(5)));
        let (graph, signals, before) = (stage.plan(&environment).await?, Signals::default(), servers.sent().len());
        let stopped = Instant::now() + Duration::from_millis(seconds * 1_000 + 500);
        let stopping = async {
            sleep_until(stopped).await;
            signals.stop.cancel();
        };
        let (result, ()) = tokio::join!(run(&environment, &slow, &graph, &signals), stopping);
        let result = result?;
        assert!(servers.sent().iter().all(|at| *at < stopped), "stopped after {seconds} s: {result:?}");
        let records = environment.inspect::<String, Record<Fleet>>().await?.state;
        let orders = records.iter().flat_map(|(_, record)| record.live()).map(|request| serde_json::to_value(&request.orders)).collect::<Result<Vec<_>, _>>()?;
        let recorded = orders.iter().filter_map(Value::as_array).flatten().filter_map(|order| order.pointer("/order/dispatch/submission/id")?.as_str()).collect::<BTreeSet<_>>();
        assert!(servers.objects().iter().all(|found| recorded.contains(found.identity.id.as_str())), "stopped after {seconds} s, an answer is missing in {recorded:?}");
        let is_done = result.unfinished.is_empty();
        recover(&environment, &slow, &graph).await?;
        assert_eq!((observed(&servers), is_done || servers.sent().len() > before), (stage.expected_servers(), true), "stopped after {seconds} s");
        if is_done {
            assert!(seconds > 7, "graph completed within {seconds} s");
            break;
        }
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn cancellation_while_writing_an_order_leaves_only_dispatched_requests_open() -> Result<(), SweepError<TestError>> {
    Pause::before_each(1, async |pause| {
        let point = Arc::clone(&pause.point);
        let (memory, servers, signals) = (Memory::default(), Servers::new(Idempotency::None), Signals::default());
        let environment = over(memory.behind(&point));
        let graph = Stage::Create.plan(&over(memory.clone())).await?;
        let mut running = pin!(run(&environment, &servers, &graph, &signals));
        let interruption = pause.during(running.as_mut()).await;
        match interruption {
            Ok(paused) => {
                signals.stop.cancel();
                paused.resume();
                running.await?;
            }
            Err(Unreached { output, .. }) => drop(output?),
        }
        let state = over(memory).inspect::<String, Record<Fleet>>().await?.state;
        let live = state.iter().flat_map(|(_, record)| record.live().map(|request| request.id)).collect::<BTreeSet<_>>();
        let owners = servers.objects().iter().filter_map(Observation::owning_request).collect::<BTreeSet<_>>();
        assert_eq!(live, owners, "{point}");
        Ok(())
    })
    .await
    .map(drop)
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_draining_run_sends_no_order_after_the_one_under_way(#[values(Stage::Create, Stage::Resize, Stage::Remove)] stage: Stage) -> Result<(), SweepError<TestError>> {
    Pause::before_each(1, async |pause| {
        let point = Arc::clone(&pause.point);
        let ((memory, servers), signals) = (prepare(stage, Idempotency::None).await?, Signals::default());
        let environment = over(memory.clone());
        let graph = stage.plan(&environment).await?;
        let (store, supplier) = (over(memory.behind(&point)), servers.behind(&point));
        let mut running = pin!(run(&store, &supplier, &graph, &signals));
        let interruption = pause.during(running.as_mut()).await;
        match interruption {
            Ok(paused) => {
                let sent = servers.sent().len();
                signals.drain.cancel();
                paused.resume();
                running.await?;
                assert_eq!(servers.sent().len(), sent, "{point}");
            }
            Err(Unreached { output, .. }) => drop(output?),
        }
        recover(&environment, &servers, &graph).await?;
        assert_eq!(observed(&servers), stage.expected_servers(), "{point}");
        Ok(())
    })
    .await
    .map(drop)
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_draining_run_marks_and_repeats_nothing_after_reading_the_object(#[values(Order::Adopt, Order::Release, Order::Repeat)] order: Order) -> Result<(), SweepError<TestError>> {
    Pause::before_each(1, async |pause| {
        let point = Arc::clone(&pause.point);
        let (environment, servers, signals) = (over(Memory::default()), Servers::new(Idempotency::None), Signals::default());
        let owner = (order != Order::Adopt).then(|| Owner::Request(Uuid::from_u128(7)));
        let object = servers.insert(Server::new(1), owner);
        let graph = Graph::<TestResources<String, ()>>::new([change("server".to_owned(), Action::Update, ())], [])?;
        let attempt = async |supplier: &Servers, during: &Signals| {
            let claim = environment.claim::<String, Record<TestResources<String, ()>>>(Scope::everything(), &holder("ann")).await?;
            let run = Run { limit: NonZero::<usize>::MIN, stop: during.stop.clone(), drain: Some(during.drain.clone()), records: Some(&claim), .. };
            let execution = graph.clone().execute(&run, async |step| {
                match order {
                    Order::Adopt => drop(step.adopt(supplier, &object.identity.id, None).await?),
                    Order::Release => step.release(supplier, &object).await?,
                    Order::Repeat => drop(step.change(supplier, &object, Update::Stop, None).await?),
                }
                Ok::<_, TestError>(Outputs::default())
            });
            let result = execution.await;
            claim.release().await?;
            Ok::<_, TestError>(result)
        };
        if order == Order::Repeat {
            let cut = Fault::CrashBefore.at(1);
            assert!(cut.run(attempt(&servers.behind(&cut), &Signals::default())).await.is_none(), "the first run ended before {cut}");
            sleep(environment.lease * 2).await;
        }
        let supplier = servers.behind(&point);
        let mut running = pin!(attempt(&supplier, &signals));
        let interruption = pause.during(running.as_mut()).await;
        match interruption {
            Ok(paused) => {
                let sent = servers.sent().len();
                signals.drain.cancel();
                paused.resume();
                running.await?;
                assert_eq!(servers.sent().len(), sent, "{point}");
            }
            Err(Unreached { output, .. }) => drop(output?),
        }
        let resumed = attempt(&servers, &Signals::default()).await?;
        assert_eq!(resumed.completed.len(), 1, "{point}: {resumed:?}");
        Ok(())
    })
    .await
    .map(drop)
}

#[property_test]
fn claim_takeover_creates_each_server_once(schedule: Schedule, is_repeatable: bool) {
    let servers = block_on_paused(async {
        let servers = Servers::new(if is_repeatable { Idempotency::Name } else { Idempotency::None });
        let (environment, running) = (over(Memory::default()), Signals::default());
        let graph = Stage::Create.plan(&environment).await?;
        let takeover = async {
            environment.take_over(&Scope::everything()).await?;
            run(&environment, &servers, &graph, &running).await
        };
        schedule.run([run(&environment, &servers, &graph, &running).boxed_local(), takeover.boxed_local()]).await;
        recover(&environment, &servers, &graph).await?;
        Ok::<_, TestError>(servers)
    })??;
    let owners = servers.objects().iter().filter_map(Observation::owning_request).collect::<BTreeSet<_>>();
    prop_assert_eq!((observed(&servers), owners.len()), (Stage::Create.expected_servers(), 2));
}
