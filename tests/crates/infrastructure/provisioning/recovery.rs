use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;

use futures::FutureExt;
use proptest::prelude::prop_assert_eq;
use proptest::property_test;
use proptest::sample::Index;
use rstest::rstest;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;
use zirbana_accounts::{Observation, Recorded, Replay};
use zirbana_faults::{Broken, Fault, interleaved, order, paused, sweep};
use zirbana_provisioning::execution::{ChangeError, Execution, Failure, Fault as Refused, Outputs, Run};
use zirbana_provisioning::graph::{Action, Change, Graph, Input, Output};
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::{Claim, Environment, Scope, StateFailure};
use zirbana_state_tests::{Memory, holder, over};

use crate::{Alteration, Cloud, Failed, Server, Servers, change, cloud};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
enum Stage {
    Create,
    Resize,
    Remove,
}

impl Stage {
    fn graph(self, state: &zirbana_state::Snapshot<String, Record<String>>) -> Result<Graph<String, Self>, Failed> {
        let [disk, server] = ["disk", "server"].map(str::to_owned);
        let planned = |address: &String| Change {
            basis: state.get(address).and_then(Record::basis),
            outputs: if self == Self::Remove { [].into() } else { [("made".to_owned(), Output::of::<Recorded>())].into() },
            scope: Some("account".to_owned()),
            ..change(
                address.clone(),
                match self {
                    Self::Create => Action::Create,
                    Self::Resize => Action::Update,
                    Self::Remove => Action::Remove,
                },
                self,
            )
        };
        let inputs = if self == Self::Remove { [].into() } else { [("disk".to_owned(), Input::of::<Recorded>(disk.clone(), "made"))].into() };
        Ok(Graph::new([Change { inputs, ..planned(&server) }, planned(&disk)], state.iter())?)
    }

    fn leaves(self) -> Vec<Server> {
        match self {
            Self::Create => vec![Server::made(1); 2],
            Self::Resize => vec![Server::made(2); 2],
            Self::Remove => Vec::new(),
        }
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

type Ended = Execution<String, Failed>;

type Held = Claim<String, Record<String>>;

async fn planned(environment: &Environment, stage: Stage) -> Result<Graph<String, Stage>, Failed> { stage.graph(&environment.inspect().await?.state) }

async fn run(environment: &Environment, cloud: &Cloud, graph: &Graph<String, Stage>, stop: &CancellationToken) -> Result<Ended, StateFailure> {
    let claim: Held = environment.claim(Scope::everything(), &holder("ann")).await?;
    let (run, cloud) = (Run { limit: NonZero::<usize>::MIN, stop: stop.clone(), records: (&claim).into(), .. }, &Servers(cloud.clone()));
    let execution = graph.clone().execute(&run, async |step, stage| {
        let held = step.standing().and_then(|outputs| Recorded::deserialize(outputs.values.get("made")?).ok());
        let made = match (stage, held) {
            (Stage::Create, _) => Recorded { identity: step.create(cloud, 1).await?.identity, owner: Some(step.request.id), account: None },
            (Stage::Resize, Some(held)) => {
                step.change(cloud, &held, Alteration::Stop, None).await?;
                step.change(cloud, &held, Alteration::Resize(2), None).await?;
                step.change(cloud, &held, Alteration::Start, None).await?;
                held
            }
            (Stage::Remove, Some(held)) => return Ok(step.remove(cloud, &held).await.map(|()| Outputs::default())?),
            (Stage::Resize | Stage::Remove, None) => return Err(Failed::Drawn),
        };
        Ok(Outputs::default().with("made", &made)?)
    });
    let ended = execution.await;
    claim.release().await?;
    Ok(ended)
}

async fn finished(environment: &Environment, cloud: &Cloud, graph: &Graph<String, Stage>) -> Result<(), Failed> {
    let running = CancellationToken::new();
    let mut ended = run(environment, cloud, graph, &running).await?;
    let lost = ended.failed.values().filter_map(|failure| match failure {
        Failed::Supplier(Failure::Change(ChangeError { address, request: Some(request), fault: Refused::Unresolved(_) })) => Some((address.clone(), *request)),
        _ => None,
    });
    let lost = lost.collect::<Vec<_>>();
    if !lost.is_empty() {
        assert_eq!(cloud.replay, Replay::Mark, "an order that can be repeated is never left to an operator");
        let claim: Held = environment.claim(Scope::everything(), &holder("eve")).await?;
        for (address, request) in lost {
            let made = cloud.objects().into_iter().find(|found| found.is_owned_by(request)).map(|found| found.identity.id);
            let mut record = claim.state().get(&address).cloned().unwrap_or_default();
            record.decide(request, made.as_deref()).map_err(|fault| Failed::Change(ChangeError { address: address.clone(), request: Some(request), fault }))?;
            claim.set(address, Some(record)).await?;
        }
        claim.release().await?;
        ended = run(environment, cloud, graph, &running).await?;
    }
    assert!(ended.failed.is_empty() && ended.withheld.is_empty(), "the next run ends what a cut one began: {ended:?}");
    let stands = async || Ok::<_, Failed>((cloud.sent().len(), environment.inspect::<String, Record<String>>().await?.state.basis()?));
    let before = stands().await?;
    let again = run(environment, cloud, graph, &running).await?;
    assert_eq!((again.completed.len(), stands().await?), (2, before.clone()), "the same graph again sends and records nothing");
    checked(environment).await?;
    assert_eq!(stands().await?, before, "a check that finds everything as recorded writes nothing");
    Ok(())
}

async fn checked(environment: &Environment) -> Result<(), Failed> {
    let claim: Held = environment.claim(Scope::everything(), &holder("ann")).await?;
    let state = claim.state();
    let standing = state.iter().filter_map(|(address, record)| Some((address, record.standing.as_ref()?)));
    let check = |(address, held): (&String, &Request<String>)| Change { action: Action::Check, basis: Some(held.id), dependencies: held.dependencies.clone(), ..held.resumed(address.clone()) };
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: (&claim).into(), .. };
    let execution = Graph::new(standing.map(check), state.iter())?.execute(&run, async |step, _| step.standing().cloned().ok_or(Failed::Drawn)).await;
    assert!(execution.failed.is_empty() && execution.withheld.is_empty(), "{execution:?}");
    Ok(claim.release().await?)
}

async fn reached(stage: Stage, replay: Replay) -> Result<(Memory, Cloud), Failed> {
    let (memory, cloud) = (Memory::default(), cloud(replay));
    for earlier in [Stage::Create, Stage::Resize].into_iter().filter(|earlier| *earlier < stage) {
        let environment = over(memory.clone());
        finished(&environment, &cloud, &planned(&environment, earlier).await?).await?;
    }
    Ok((memory, cloud))
}

fn observed(cloud: &Cloud) -> Vec<Server> { cloud.objects().into_iter().map(|found| found.observed).collect() }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_graph_cut_at_any_effect_ends_as_an_uninterrupted_one_and_buys_once(
    #[values(Stage::Create, Stage::Resize, Stage::Remove)] stage: Stage,
    #[values(Replay::Name, Replay::Mark)] replay: Replay,
    #[values(Fault::Unsent, Fault::Unanswered, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault,
) -> Result<(), Broken<Failed>> {
    sweep(fault, 1, async |line| {
        let (memory, cloud) = reached(stage, replay).await?;
        let environment = over(memory.clone());
        let graph = planned(&environment, stage).await?;
        drop(line.until_killed(run(&over(memory.behind(line)), &cloud.behind(line), &graph, &CancellationToken::new())).await);
        sleep(environment.lease * 2).await;
        finished(&environment, &cloud, &graph).await?;
        assert_eq!(observed(&cloud), stage.leaves(), "{line}");
        Ok(())
    })
    .await
    .map(drop)
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_run_stopped_at_any_second_sends_nothing_more_and_keeps_the_late_answer(#[values(Stage::Create, Stage::Resize, Stage::Remove)] stage: Stage) -> Result<(), Failed> {
    for seconds in 0.. {
        let (memory, cloud) = reached(stage, Replay::Mark).await?;
        let (environment, slow) = (over(memory), cloud.slowed(Duration::from_secs(2), Duration::from_secs(5)));
        let (graph, stop, before) = (planned(&environment, stage).await?, CancellationToken::new(), cloud.sent().len());
        let stopped = Instant::now() + Duration::from_millis(seconds * 1_000 + 500);
        let stopping = async {
            tokio::time::sleep_until(stopped).await;
            stop.cancel();
        };
        let (ended, ()) = tokio::join!(run(&environment, &slow, &graph, &stop), stopping);
        let (ended, sent) = (ended?, cloud.sent());
        assert!(sent.iter().all(|at| *at < stopped), "stopped after {seconds} s: {ended:?}");
        let records = environment.inspect::<String, Record<String>>().await?.state;
        let kept = records.iter().map(|(_, record)| serde_json::to_string(record)).collect::<Result<String, _>>()?;
        assert!(cloud.objects().iter().all(|found| kept.contains(&found.identity.id)), "stopped after {seconds} s, an answer is missing in {kept}");
        let is_done = ended.failed.is_empty() && ended.withheld.is_empty();
        finished(&environment, &slow, &graph).await?;
        assert_eq!((observed(&cloud), is_done || cloud.sent().len() > before), (stage.leaves(), true), "stopped after {seconds} s");
        if is_done {
            assert!(seconds > 7, "the graph ended within {seconds} s");
            break;
        }
    }
    Ok(())
}

#[property_test]
fn two_runs_of_one_graph_buy_once_when_the_second_takes_over_at_any_moment(#[strategy = order()] order: Vec<Index>, is_repeatable: bool) {
    let cloud = paused(async {
        let (memory, cloud) = reached(Stage::Create, if is_repeatable { Replay::Name } else { Replay::Mark }).await?;
        let (environment, running) = (over(memory), CancellationToken::new());
        let graph = planned(&environment, Stage::Create).await?;
        let taking = async {
            environment.take_over(&Scope::everything()).await?;
            run(&environment, &cloud, &graph, &running).await
        };
        interleaved(&order, [run(&environment, &cloud, &graph, &running).boxed_local(), taking.boxed_local()]).await;
        finished(&environment, &cloud, &graph).await?;
        Ok::<_, Failed>(cloud)
    })??;
    let owners = cloud.objects().iter().filter_map(Observation::owning_request).collect::<BTreeSet<_>>();
    prop_assert_eq!((observed(&cloud), owners.len()), (Stage::Create.leaves(), 2));
}
