use core::{num::NonZero, time::Duration};
use std::collections::BTreeSet;

use futures::FutureExt;
use proptest::{prelude::prop_assert_eq, property_test, sample::Index};
use rstest::rstest;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;
use zirbana_accounts::{Observation, Recorded, Replay, Submission};
use zirbana_faults::{Broken, Fault, interleaved, order, paused, sweep};
use zirbana_provisioning::execution::{self, ChangeError, Execution, Failure, Outputs, Run};
use zirbana_provisioning::graph::{Action, Change, Graph, Input, Output};
use zirbana_provisioning::record::Record;
use zirbana_state::{Environment, Scope, StateFailure};
use zirbana_state_tests::{Memory, holder, over};

use crate::servers::{Server, Servers, Update};
use crate::{TestError, change};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Reply {
    submission: Submission,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
enum Stage {
    Create,
    Resize,
    Remove,
}

impl Stage {
    async fn plan(self, environment: &Environment) -> Result<Graph<String, Self>, TestError> {
        let state = environment.inspect::<String, Record<String>>().await?.state;
        let action = match self {
            Self::Create => Action::Create,
            Self::Resize => Action::Update,
            Self::Remove => Action::Remove,
        };
        let resource = |address: String| Change {
            basis: state.get(&address).and_then(Record::basis),
            scope: Some("account".to_owned()),
            outputs: (self != Self::Remove).then(|| ("resource".to_owned(), Output::of::<Recorded>())).into_iter().collect(),
            ..change(address, action, self)
        };
        let disk = resource("disk".to_owned());
        let inputs = (self != Self::Remove).then(|| ("disk".to_owned(), Input::of::<Recorded>(disk.address.clone(), "resource"))).into_iter().collect();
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

// --- [FIXTURES] ------------------------------------------------------------------------

async fn run(environment: &Environment, servers: &Servers, graph: &Graph<String, Stage>, stop: &CancellationToken) -> Result<Execution<String, TestError>, StateFailure> {
    let claim = environment.claim::<String, Record<String>>(Scope::everything(), &holder("ann")).await?;
    let run = Run { limit: NonZero::<usize>::MIN, stop: stop.clone(), records: Some(&claim), .. };
    let execution = graph.clone().execute(&run, async |step, stage| {
        let previous = step.standing().and_then(|outputs| outputs.values.get("resource")).map(Recorded::deserialize).transpose()?;
        let output = |resource: &Recorded| Outputs::default().with("resource", resource).map_err(TestError::from);
        match (stage, previous) {
            (Stage::Create, _) => output(&Recorded { identity: step.create(servers, 1).await?.identity, owner: Some(step.request.id), account: None, scope: None }),
            (Stage::Resize, Some(recorded)) => {
                for update in [Update::Stop, Update::Resize(2), Update::Start] {
                    step.change(servers, &recorded, update, None).await?;
                }
                output(&recorded)
            }
            (Stage::Remove, Some(recorded)) => step.remove(servers, &recorded).await.map(|()| Outputs::default()).map_err(TestError::from),
            (Stage::Resize | Stage::Remove, None) => Err(TestError::Fixture),
        }
    });
    let result = execution.await;
    claim.release().await?;
    Ok(result)
}

async fn recover(environment: &Environment, servers: &Servers, graph: &Graph<String, Stage>) -> Result<(), TestError> {
    let running = CancellationToken::new();
    let initial = run(environment, servers, graph, &running).await?;
    let mut unresolved = initial
        .failed
        .values()
        .filter_map(|failure| match failure {
            TestError::Supplier(Failure::Change(ChangeError { address, request: Some(request), fault: execution::Fault::Unresolved(_) })) => Some((address, *request)),
            _ => None,
        })
        .peekable();
    let result = if unresolved.peek().is_some() {
        assert_eq!(servers.replay, Replay::Mark, "repeatable requests require no operator decision");
        let claim = environment.claim::<String, Record<String>>(Scope::everything(), &holder("eve")).await?;
        for (address, request) in unresolved {
            let object_id = servers.objects().into_iter().find(|found| found.is_owned_by(request)).map(|found| found.identity.id);
            let mut record = claim.state().get(address).cloned().unwrap_or_default();
            record.decide(request, object_id.as_deref()).map_err(|fault| TestError::Change(ChangeError { address: address.clone(), request: Some(request), fault }))?;
            claim.set(address.clone(), Some(record)).await?;
        }
        claim.release().await?;
        run(environment, servers, graph, &running).await?
    } else {
        initial
    };
    assert!(result.failed.is_empty() && result.withheld.is_empty(), "recovery failed: {result:?}");
    let snapshot = async || Ok::<_, TestError>((servers.sent().len(), environment.inspect::<String, Record<String>>().await?.state.basis()?));
    let before = snapshot().await?;
    let replay = run(environment, servers, graph, &running).await?;
    assert_eq!((replay.completed.len(), &snapshot().await?), (2, &before), "replaying the graph must preserve requests and records");
    check_records(environment).await?;
    assert_eq!(snapshot().await?, before, "unchanged resources require no writes");
    Ok(())
}

async fn check_records(environment: &Environment) -> Result<(), TestError> {
    let claim = environment.claim::<String, Record<String>>(Scope::everything(), &holder("ann")).await?;
    let state = claim.state();
    let changes = state.iter().filter_map(|(address, record)| {
        let request = record.standing.as_ref()?;
        Some(Change { action: Action::Check, basis: Some(request.id), dependencies: request.dependencies.clone(), ..request.resumed(address.clone()) })
    });
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&claim), .. };
    let execution = Graph::new(changes, state.iter())?.execute(&run, async |step, _| step.standing().cloned().ok_or(TestError::Fixture)).await;
    assert!(execution.failed.is_empty() && execution.withheld.is_empty(), "{execution:?}");
    Ok(claim.release().await?)
}

async fn prepare(stage: Stage, replay: Replay) -> Result<(Memory, Servers), TestError> {
    let (memory, servers) = (Memory::default(), Servers::new(replay));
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
    #[values(Replay::Name, Replay::Mark)] replay: Replay,
    #[values(Fault::Unsent, Fault::Unanswered, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault,
) -> Result<(), Broken<TestError>> {
    sweep(fault, 1, async |line| {
        let (memory, servers) = prepare(stage, replay).await?;
        let environment = over(memory.clone());
        let graph = stage.plan(&environment).await?;
        drop(line.until_killed(run(&over(memory.behind(line)), &servers.behind(line), &graph, &CancellationToken::new())).await);
        sleep(environment.lease * 2).await;
        recover(&environment, &servers, &graph).await?;
        assert_eq!(observed(&servers), stage.expected_servers(), "{line}");
        Ok(())
    })
    .await
    .map(drop)
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn cancellation_stops_submissions_and_records_late_replies(#[values(Stage::Create, Stage::Resize, Stage::Remove)] stage: Stage) -> Result<(), TestError> {
    for seconds in 0.. {
        let (memory, servers) = prepare(stage, Replay::Mark).await?;
        let (environment, slow) = (over(memory), servers.delayed(Duration::from_secs(2), Duration::from_secs(5)));
        let (graph, stop, before) = (stage.plan(&environment).await?, CancellationToken::new(), servers.sent().len());
        let stopped = Instant::now() + Duration::from_millis(seconds * 1_000 + 500);
        let stopping = async {
            tokio::time::sleep_until(stopped).await;
            stop.cancel();
        };
        let (result, ()) = tokio::join!(run(&environment, &slow, &graph, &stop), stopping);
        let result = result?;
        assert!(servers.sent().iter().all(|at| *at < stopped), "stopped after {seconds} s: {result:?}");
        let records = environment.inspect::<String, Record<String>>().await?.state;
        let replies = records.iter().flat_map(|(_, record)| record.live()).map(|request| {
            let reply = Reply::deserialize(request.receipt.as_ref().ok_or(TestError::Fixture)?)?;
            reply.submission.id.ok_or(TestError::Fixture)
        });
        let recorded = replies.collect::<Result<BTreeSet<_>, _>>()?;
        assert!(servers.objects().iter().all(|found| recorded.contains(&found.identity.id)), "stopped after {seconds} s, an answer is missing in {recorded:?}");
        let is_done = result.failed.is_empty() && result.withheld.is_empty();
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
async fn cancellation_while_writing_an_order_leaves_only_dispatched_requests_open() -> Result<(), Broken<TestError>> {
    sweep(Fault::Held, 1, async |line| {
        let (memory, servers, stop) = (Memory::default(), Servers::new(Replay::Mark), CancellationToken::new());
        let environment = over(memory.behind(line));
        let graph = Stage::Create.plan(&over(memory.clone())).await?;
        let running = run(&environment, &servers, &graph, &stop);
        tokio::pin!(running);
        if line.until_killed(&mut running).await.transpose()?.is_none() {
            stop.cancel();
            line.release();
            running.await?;
        }
        let state = over(memory).inspect::<String, Record<String>>().await?.state;
        let live = state.iter().flat_map(|(_, record)| record.live().map(|request| request.id)).collect::<BTreeSet<_>>();
        let owners = servers.objects().iter().filter_map(Observation::owning_request).collect::<BTreeSet<_>>();
        assert_eq!(live, owners, "{line}");
        Ok(())
    })
    .await
    .map(drop)
}

#[property_test]
fn claim_takeover_creates_each_server_once(#[strategy = order()] order: Vec<Index>, is_repeatable: bool) {
    let servers = paused(async {
        let servers = Servers::new(if is_repeatable { Replay::Name } else { Replay::Mark });
        let (environment, running) = (over(Memory::default()), CancellationToken::new());
        let graph = Stage::Create.plan(&environment).await?;
        let takeover = async {
            environment.take_over(&Scope::everything()).await?;
            run(&environment, &servers, &graph, &running).await
        };
        interleaved(&order, [run(&environment, &servers, &graph, &running).boxed_local(), takeover.boxed_local()]).await;
        recover(&environment, &servers, &graph).await?;
        Ok::<_, TestError>(servers)
    })??;
    let owners = servers.objects().iter().filter_map(Observation::owning_request).collect::<BTreeSet<_>>();
    prop_assert_eq!((observed(&servers), owners.len()), (Stage::Create.expected_servers(), 2));
}
