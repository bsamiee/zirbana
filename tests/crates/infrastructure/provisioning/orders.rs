use core::{assert_matches, cell::Cell, num::NonZero, ops::Range, time::Duration};
use std::collections::BTreeSet;

use rstest::rstest;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_accounts::{Idempotency, ObjectReference, Observation, Owner, Progress, Refusal, Supplier};
use zirbana_faults::{Fault, SweepError, sweep};
use zirbana_provisioning::errors::{self, Failure};
use zirbana_provisioning::execution::{Execution, Run, Unfinished};
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_provisioning::outputs::{Outputs, Secret};
use zirbana_provisioning::record::{Record, Waiting};
use zirbana_state::{Claim, Partition, Scope, StateFailure};
use zirbana_state_tests::{Memory, holder, over};

use crate::servers::{Server, Servers, Update};
use crate::{TestError, TestResources, change, claim_state};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Completed,
    Withheld,
    Awaiting,
    Open,
    Stale,
    Unfinished,
    Underway,
    Unresolved,
    Rejected,
    Refused(Refusal),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Order {
    Create(u32),
    CreateTwo,
    CreateThenResize,
    ReplaceAndRemoveAbandoned,
    Adopt,
    AdoptThenResize,
    AdoptOrCreate,
    Resize,
    ResizeOnceStopped,
    ResizeAndStart,
    Release,
}

#[derive(Debug, Clone, Copy)]
enum PriorRequest {
    Completed,
    Cut,
    ReadRefused,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn owned_server(servers: &Servers) -> ObjectReference { servers.insert(Server::new(1), Some(Owner::Request(Uuid::from_u128(7)))) }

fn stopped_server(servers: &Servers) -> ObjectReference { servers.insert(Server::new(1).updated(Update::Stop), Some(Owner::Request(Uuid::from_u128(7)))) }

fn plan(order: Order) -> Change<TestResources<String, Order>> { change("server".to_owned(), Action::Create, order) }

fn record(claim: &Claim<String, Record<TestResources<String, Order>>>) -> Record<TestResources<String, Order>> { claim.state().get(&"server".to_owned()).cloned().unwrap_or_default() }

async fn execute(
    claim: &Claim<String, Record<TestResources<String, Order>>>,
    servers: &Servers,
    plan: Change<TestResources<String, Order>>,
    held: Option<&ObjectReference>,
    settles: bool,
) -> Result<Outcome, TestError> {
    let supplier: &dyn Supplier<Server> = servers;
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(claim), settles, .. };
    let needs = plan.dependencies.keys().cloned().map(|address| change(address, Action::Keep, plan.work));
    let graph = Graph::new(needs.chain([plan.clone()]), claim.state().iter())?;
    let execution = graph.execute(&run, async |step| {
        match (step.change.work, held) {
            (Order::Create(size), _) => drop(step.create(servers, size).await?),
            (Order::CreateTwo, _) => {
                step.create(servers, 1).await?;
                step.create(servers, 2).await?;
            }
            (Order::CreateThenResize, _) => {
                let (created, _) = step.create(servers, 1).await?;
                match step.change(servers, &created, Update::Resize(2), None).await {
                    Err(Failure::Effect(unread)) if unread.refusal() != Some(Refusal::State("stop the server before resizing")) => return Err(TestError::Supplier(Failure::Effect(unread))),
                    resized => {
                        let stopped = step.change(servers, &created, Update::Stop, None).await;
                        resized.and(stopped)?;
                    }
                }
            }
            (Order::ReplaceAndRemoveAbandoned, _) => {
                step.create(servers, 3).await?;
                for (owner, found) in step.abandoned(servers).await? {
                    step.remove(servers, &supplier.record(&found, Some(owner)).await.map_err(Failure::Effect)?).await?;
                }
            }
            (Order::Adopt, Some(held)) => drop(step.adopt(servers, &held.identity.id, None).await?),
            (Order::AdoptThenResize, Some(held)) => {
                let (adopted, _) = step.adopt(servers, &held.identity.id, None).await?;
                step.change(servers, &adopted, Update::Resize(2), None).await?;
            }
            (Order::AdoptOrCreate, _) =>
                if step.adopt(servers, "object-9", None).await.is_err() {
                    step.create(servers, 1).await?;
                },
            (Order::Resize, Some(held)) => {
                step.change(servers, held, Update::Stop, Some(Update::ForceStop)).await?;
                step.change(servers, held, Update::Resize(2), None).await?;
            }
            (Order::ResizeOnceStopped, Some(held)) => {
                if supplier.require(held).await.map_err(Failure::Effect)?.observed.running {
                    step.change(servers, held, Update::Stop, None).await?;
                }
                step.change(servers, held, Update::Resize(2), None).await?;
            }
            (Order::ResizeAndStart, Some(held)) =>
                for update in [Update::Stop, Update::Resize(2), Update::Start] {
                    step.change(servers, held, update, None).await?;
                },
            (Order::Release, Some(held)) => step.release(servers, held).await?,
            (Order::Adopt | Order::AdoptThenResize | Order::Resize | Order::ResizeOnceStopped | Order::ResizeAndStart | Order::Release, None) => return Err(TestError::Fixture),
        }
        Ok(Outputs::default())
    });
    let Execution { completed, mut unfinished } = execution.await;
    let ended = unfinished.remove(&plan.address);
    assert!(unfinished.is_empty(), "unexpected dependency failures: {unfinished:?}");
    match ended {
        None => completed.contains_key(&plan.address).then_some(Outcome::Completed).ok_or(TestError::Fixture),
        Some(Unfinished::Withheld(_)) => Ok(Outcome::Withheld),
        Some(Unfinished::Pending(_)) => Ok(Outcome::Awaiting),
        Some(Unfinished::Failed(TestError::Change(error) | TestError::Supplier(Failure::Change(error)))) => match error.fault {
            errors::Fault::Stale => Ok(Outcome::Stale),
            errors::Fault::Open => Ok(Outcome::Open),
            errors::Fault::Unfinished(errors::Pending::Underway) => Ok(Outcome::Underway),
            errors::Fault::Unfinished(_) => Ok(Outcome::Unfinished),
            errors::Fault::Unresolved(_) => Ok(Outcome::Unresolved),
            errors::Fault::Rejected(_) => Ok(Outcome::Rejected),
            fault => Err(errors::ChangeError { fault, ..error }.into()),
        },
        Some(Unfinished::Failed(TestError::Supplier(Failure::Effect(error)))) => error.refusal().map(Outcome::Refused).ok_or_else(|| Failure::Effect(error).into()),
        Some(Unfinished::Failed(error)) => Err(error),
    }
}

async fn cut(fault: Fault, claim: &Claim<String, Record<TestResources<String, Order>>>, servers: &Servers, plan: Change<TestResources<String, Order>>) -> Result<(), TestError> {
    let point = fault.at(1);
    let ended = point.run(execute(claim, &servers.behind(&point), plan, None, false)).await;
    ended.is_none().ok_or(TestError::Fixture)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::stale_basis(PriorRequest::Completed, |change, _| Change { work: Order::Create(2), ..change }, Outcome::Stale, &[1])]
#[case::current_basis(PriorRequest::Completed, |change, basis| Change { work: Order::Create(2), basis, ..change }, Outcome::Completed, &[1, 2])]
#[case::cut_order_of_another_size(PriorRequest::Cut, |change, _| Change { work: Order::Create(2), ..change }, Outcome::Open, &[1])]
#[case::cut_order_in_another_account(PriorRequest::Cut, |change, _| Change { scope: Some("other".to_owned()), ..change }, Outcome::Open, &[1])]
#[case::cut_order_with_a_new_dependency(PriorRequest::Cut, |change, _| Change { dependencies: [("network".to_owned(), BTreeSet::new())].into(), ..change }, Outcome::Open, &[1])]
#[case::cut_order_that_may_be_replaced_with_a_new_dependency(PriorRequest::Cut,
    |change, _| Change { supersedes: true, dependencies: [("network".to_owned(), BTreeSet::new())].into(), ..change }, Outcome::Completed, &[1])]
#[case::cut_order_that_may_be_replaced_with_a_new_input(PriorRequest::Cut,
    |change, _| Change { supersedes: true, dependencies: [("network".to_owned(), BTreeSet::new())].into(), inputs: ["network".to_owned()].into(), ..change }, Outcome::Open, &[1])]
#[case::completed_new_dependency(PriorRequest::Completed, |change, _| Change { dependencies: [("network".to_owned(), BTreeSet::new())].into(), ..change }, Outcome::Stale, &[1])]
#[case::keep_during_unanswered_order(PriorRequest::Cut, |change, _| Change { action: Action::Keep, ..change }, Outcome::Open, &[1])]
#[case::unsent_request(PriorRequest::ReadRefused, |change, _| Change { work: Order::Create(2), ..change }, Outcome::Completed, &[2])]
#[tokio::test(start_paused = true)]
async fn a_new_plan_must_match_the_recorded_basis_and_any_open_request(
    #[case] prior: PriorRequest,
    #[case] next: fn(Change<TestResources<String, Order>>, Option<Uuid>) -> Change<TestResources<String, Order>>,
    #[case] expected: Outcome,
    #[case] sizes: &[u32],
) -> Result<(), TestError> {
    let (claim, servers, first) = (claim_state().await?, Servers::new(Idempotency::None), plan(Order::Create(1)));
    match prior {
        PriorRequest::Completed => assert_eq!(execute(&claim, &servers, first.clone(), None, false).await?, Outcome::Completed),
        PriorRequest::Cut => cut(Fault::CrashAfter, &claim, &servers, first.clone()).await?,
        PriorRequest::ReadRefused => {
            servers.refuse_reads(Some(Refusal::State("closed")));
            assert_eq!(execute(&claim, &servers, first.clone(), None, false).await?, Outcome::Refused(Refusal::State("closed")));
            servers.refuse_reads(None);
        }
    }
    let previous = record(&claim);
    let revised = next(first, previous.basis());
    assert_eq!(execute(&claim, &servers, revised, None, false).await?, expected, "plan acceptance must match execution");
    assert_eq!(servers.objects().iter().map(|found| found.observed.size).collect::<Vec<_>>(), sizes);
    Ok(())
}

#[rstest]
#[case::unreadable_account(Order::Create(1), |servers: &Servers| { servers.refuse_reads(Some(Refusal::State("closed"))); None }, Outcome::Refused(Refusal::State("closed")), 0, false)]
#[case::failed_creation_with_object(Order::Create(1), |servers: &Servers| { servers.set_outcome(Progress::Failed { reason: "no capacity".to_owned() }, true); None }, Outcome::Rejected, 1, true)]
#[case::expired_operation(Order::Create(1), |servers: &Servers| { servers.set_outcome(Progress::Expired, false); None }, Outcome::Unresolved, 1, false)]
#[case::pending_approval(Order::Create(1), |servers: &Servers| { servers.set_outcome(Progress::Awaiting("a signature".to_owned()), false); None }, Outcome::Awaiting, 1, false)]
#[case::resize_refused_after_creation(Order::CreateThenResize, |_: &Servers| None, Outcome::Refused(Refusal::State("stop the server before resizing")), 2, true)]
#[case::unowned_server(Order::Adopt, |servers: &Servers| Some(servers.insert(Server::new(1), None)), Outcome::Completed, 1, true)]
#[case::resize_refused_after_adoption(Order::AdoptThenResize, |servers: &Servers| Some(servers.insert(Server::new(1), None)),
    Outcome::Refused(Refusal::State("stop the server before resizing")), 1, true)]
#[case::creation_as_nothing_was_there_to_adopt(Order::AdoptOrCreate, |_: &Servers| None, Outcome::Completed, 1, true)]
#[case::foreign_owner(Order::Adopt, |servers: &Servers| Some(owned_server(servers)), Outcome::Refused(Refusal::Foreign), 0, false)]
#[case::replaced_server(Order::Resize, |servers: &Servers| { let held = owned_server(servers); servers.alter(&held.identity.id,
    |found| found.identity.immutable.push('2')); Some(held) }, Outcome::Refused(Refusal::Replaced), 0, false)]
#[case::ownership_changed(Order::Resize, |servers: &Servers| { let held = owned_server(servers); servers.alter(&held.identity.id,
    |found| found.owner = Some(Owner::Request(Uuid::nil()))); Some(held) }, Outcome::Refused(Refusal::Foreign), 0, false)]
#[tokio::test(start_paused = true)]
async fn supplier_outcome_determines_the_recorded_object_and_open_request(
    #[case] order: Order,
    #[case] prepared: fn(&Servers) -> Option<ObjectReference>,
    #[case] expected: Outcome,
    #[case] sent: usize,
    #[case] holds: bool,
) -> Result<(), TestError> {
    let (claim, servers) = (claim_state().await?, Servers::new(Idempotency::None));
    let held = prepared(&servers);
    let outcome = execute(&claim, &servers, plan(order), held.as_ref(), false).await?;
    let recorded = record(&claim);
    let is_open = matches!(expected, Outcome::Unresolved | Outcome::Awaiting);
    let is_completed = expected == Outcome::Completed;
    assert_eq!((outcome, servers.sent().len(), recorded.open().is_some()), (expected, sent, is_open), "{recorded:?}");
    assert_eq!((recorded.basis().is_some(), recorded.abandoned.len()), (is_completed, usize::from(holds && !is_completed)), "{recorded:?}");
    let requires_action = recorded.open().and_then(|open| open.waiting.as_ref()).is_some_and(Waiting::requires_action);
    assert_eq!(requires_action, expected == Outcome::Awaiting, "{recorded:?}");
    let submitted = sent > 0 || matches!(order, Order::Adopt);
    assert_eq!(recorded.requests().count(), usize::from(submitted), "{recorded:?}");
    Ok(())
}

#[tokio::test]
async fn failed_adoption_stays_with_its_account_even_when_the_new_account_has_no_mark() -> Result<(), TestError> {
    let (claim, mut servers) = (claim_state().await?, Servers::new(Idempotency::None));
    servers.account = Some("production");
    let server = servers.insert(Server::new(1), None);
    let adoption = execute(&claim, &servers, plan(Order::AdoptThenResize), Some(&server), false).await?;
    assert_eq!(adoption, Outcome::Refused(Refusal::State("stop the server before resizing")));
    let recorded = record(&claim);
    let failed = recorded.abandoned.first().ok_or(TestError::Fixture)?;
    let held = failed.object().ok_or(TestError::Fixture)?;
    assert_eq!((&held.identity, held.account.as_deref(), held.owner), (&server.identity, servers.account, Some(failed.id)));
    let mut other = Servers::new(Idempotency::None);
    other.account = Some("development");
    let release = Change { action: Action::Read, basis: recorded.basis(), ..plan(Order::Release) };
    let released = execute(&claim, &other, release, Some(held), false).await?;
    assert_eq!(released, Outcome::Refused(Refusal::Invalid("the login in use is not known to reach that account")));
    assert_eq!(record(&claim), recorded);
    Ok(claim.release().await?)
}

#[rstest]
#[case::previous_creation_succeeded(Progress::Finished, &[1, 3])]
#[case::previous_creation_failed(Progress::Failed { reason: "no capacity".to_owned() }, &[3])]
#[tokio::test(start_paused = true)]
async fn failed_replacements_remain_recorded_until_cleanup(
    #[case] earlier: Progress,
    #[case] sizes: &[u32],
    #[values(Order::Create(2), Order::CreateThenResize)] order: Order,
    #[values(Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault,
) -> Result<(), SweepError<TestError>> {
    sweep(fault, 1, async |point| {
        let (memory, servers) = (Memory::default(), Servers::new(Idempotency::Name));
        let environment = over(memory.clone());
        let acquire = async || environment.claim::<_, Record<TestResources<String, Order>>>(Scope::everything(), &holder("ann")).await;
        let former = acquire().await?;
        servers.set_outcome(earlier.clone(), true);
        execute(&former, &servers, plan(Order::Create(1)), None, false).await?;
        let basis = record(&former).basis();
        former.release().await?;
        let replacing = |with| Change { action: Action::Replace, basis, ..plan(with) };
        servers.set_outcome(if matches!(order, Order::Create(_)) { Progress::Failed { reason: "no capacity".to_owned() } } else { Progress::Finished }, true);
        let interrupted = async { execute(&over(memory.behind(point)).claim(Scope::everything(), &holder("ann")).await?, &servers.behind(point), replacing(order), None, false).await };
        drop(point.run(interrupted).await);
        sleep(environment.lease * 2).await;
        let claim = acquire().await?;
        let retry = execute(&claim, &servers, replacing(order), None, false).await?;
        assert_matches!(retry, Outcome::Rejected | Outcome::Refused(_), "{point}");
        let failed = record(&claim);
        let live = failed.live().map(|request| request.id).collect::<Vec<_>>();
        let owners = servers.objects().iter().filter_map(Observation::owning_request).collect::<BTreeSet<_>>();
        assert_eq!((failed.basis(), failed.open().is_some(), live.len(), live.into_iter().collect()), (basis, false, owners.len(), owners), "{point}: {failed:?}");
        servers.set_outcome(Progress::Finished, true);
        assert_eq!(execute(&claim, &servers, replacing(Order::ReplaceAndRemoveAbandoned), None, false).await?, Outcome::Completed, "{point}");
        let remaining = servers.objects().iter().map(|found| found.observed.size).collect::<Vec<_>>();
        let current = record(&claim);
        assert_eq!((current.abandoned.len(), remaining.as_slice()), (0, sizes), "{point}: {current:?}");
        Ok(())
    })
    .await
    .map(drop)
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn an_interrupted_cleanup_still_removes_the_server_of_each_failed_order(
    #[values(Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault,
) -> Result<(), SweepError<TestError>> {
    sweep(fault, 1, async |point| {
        let (memory, servers) = (Memory::default(), Servers::new(Idempotency::Name));
        let environment = over(memory.clone());
        let claim = environment.claim(Scope::everything(), &holder("ann")).await?;
        servers.set_outcome(Progress::Failed { reason: "no capacity".to_owned() }, true);
        assert_eq!(execute(&claim, &servers, plan(Order::Create(1)), None, false).await?, Outcome::Rejected);
        let replacing = Change { action: Action::Replace, basis: record(&claim).basis(), ..plan(Order::Create(2)) };
        assert_eq!(execute(&claim, &servers, replacing.clone(), None, false).await?, Outcome::Rejected);
        claim.release().await?;
        servers.set_outcome(Progress::Finished, true);
        let cleanup = Change { work: Order::ReplaceAndRemoveAbandoned, ..replacing };
        let interrupted = async { execute(&over(memory.behind(point)).claim(Scope::everything(), &holder("ann")).await?, &servers.behind(point), cleanup.clone(), None, false).await };
        drop(point.run(interrupted).await);
        sleep(environment.lease * 2).await;
        let claim = environment.claim(Scope::everything(), &holder("ann")).await?;
        assert_eq!(execute(&claim, &servers, cleanup, None, false).await?, Outcome::Completed, "{point}");
        let sizes = servers.objects().iter().map(|found| found.observed.size).collect::<Vec<_>>();
        assert_eq!((sizes.as_slice(), record(&claim).abandoned.len()), ([3].as_slice(), 0), "{point}");
        Ok(())
    })
    .await
    .map(drop)
}

#[rstest]
#[case::two_creations_of_one_kind(Order::CreateTwo, &[Server::new(1), Server::new(2)])]
#[case::change_that_a_restart_leaves_out(Order::ResizeOnceStopped, &[Server { size: 2, running: false }])]
#[tokio::test(start_paused = true)]
async fn each_repeated_call_finds_its_own_order_after_a_cut(
    #[case] order: Order,
    #[case] expected: &[Server],
    #[values(Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault,
) -> Result<(), SweepError<TestError>> {
    sweep(fault, 1, async |point| {
        let (memory, servers) = (Memory::default(), Servers::new(Idempotency::Name));
        let environment = over(memory.clone());
        let held = (order == Order::ResizeOnceStopped).then(|| owned_server(&servers));
        let interrupted = async { execute(&over(memory.behind(point)).claim(Scope::everything(), &holder("ann")).await?, &servers.behind(point), plan(order), held.as_ref(), false).await };
        drop(point.run(interrupted).await);
        sleep(environment.lease * 2).await;
        let claim = environment.claim(Scope::everything(), &holder("ann")).await?;
        assert_eq!(execute(&claim, &servers, plan(order), held.as_ref(), false).await?, Outcome::Completed, "{point}");
        assert_eq!(servers.objects().iter().map(|found| found.observed).collect::<Vec<_>>(), expected, "{point}");
        Ok(())
    })
    .await
    .map(drop)
}

#[rstest]
#[case::which_was_not_needed(Order::ResizeAndStart, stopped_server, Server::new(2),
    |server: Server, update: Update| if matches!(update, Update::Stop) { Err(Refusal::State("in use")) } else { Ok(server.updated(update)) })]
#[case::which_had_to_be_forced(Order::Resize, owned_server, Server { size: 2, running: false },
    |server: Server, update: Update| Ok(if matches!(update, Update::Stop) { server } else { server.updated(update) }))]
#[tokio::test(start_paused = true)]
async fn a_resize_cut_at_any_call_repeats_the_stop_as_it_was(
    #[case] order: Order,
    #[case] prepared: fn(&Servers) -> ObjectReference,
    #[case] expected: Server,
    #[case] update: fn(Server, Update) -> Result<Server, Refusal>,
    #[values(Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault,
) -> Result<(), SweepError<TestError>> {
    sweep(fault, 1, async |point| {
        let (memory, servers) = (Memory::default(), Servers::new(Idempotency::Name).with_update(update));
        let (environment, held) = (over(memory.clone()), prepared(&servers));
        let resizing = async |environment: &Partition, servers: &Servers| {
            let claim = environment.claim(Scope::everything(), &holder("ann")).await?;
            execute(&claim, servers, Change { within: Some(Duration::from_mins(2)), ..plan(order) }, Some(&held), false).await
        };
        drop(point.run(resizing(&over(memory.behind(point)), &servers.behind(point))).await);
        sleep(environment.lease * 2).await;
        assert_eq!(resizing(&environment, &servers).await?, Outcome::Completed, "{point}");
        assert_eq!(servers.objects().iter().map(|found| found.observed).collect::<Vec<_>>(), [expected], "{point}");
        Ok(())
    })
    .await
    .map(drop)
}

#[rstest]
#[case::beside_a_current_server(true)]
#[case::as_the_only_server_of_the_record(false)]
#[tokio::test(start_paused = true)]
async fn an_adopted_server_that_a_failed_request_leaves_is_released_and_stays(#[case] has_current: bool) -> Result<(), TestError> {
    let (claim, servers) = (claim_state().await?, Servers::new(Idempotency::None));
    if has_current {
        assert_eq!(execute(&claim, &servers, plan(Order::Create(1)), None, false).await?, Outcome::Completed);
    }
    let replacing = |order, basis| Change { action: Action::Replace, basis, ..plan(order) };
    let (basis, adopted) = (record(&claim).basis(), servers.insert(Server::new(1), None));
    let refused = execute(&claim, &servers, replacing(Order::AdoptThenResize, basis), Some(&adopted), false).await?;
    assert_eq!(refused, Outcome::Refused(Refusal::State("stop the server before resizing")));
    assert_eq!((record(&claim).basis(), record(&claim).abandoned.len()), (basis, 1), "the current server stays beside the adopted one");
    assert_eq!(execute(&claim, &servers, replacing(Order::ReplaceAndRemoveAbandoned, record(&claim).basis()), None, false).await?, Outcome::Completed);
    let owners = servers.objects().into_iter().filter(|found| found.identity == adopted.identity).map(|found| found.owning_request().filter(|owner| !owner.is_nil())).collect::<Vec<_>>();
    assert_eq!((owners, record(&claim).abandoned.len()), (vec![None], 0), "the adopted server stands without a mark");
    Ok(())
}

#[rstest]
#[case::after_rejection(true)]
#[case::unrecorded(false)]
#[tokio::test]
async fn takeover_prevents_the_former_worker_from_restarting_the_server(#[case] recorded: bool) -> Result<(), TestError> {
    let servers = Servers::new(Idempotency::Name).with_update(|server, update| match update {
        Update::Resize(_) => Err(Refusal::State("no capacity")),
        _ => Ok(server.updated(update)),
    });
    let held = owned_server(&servers);
    let environment = over(Memory::default());
    let claim = environment.claim::<_, Record<TestResources<String, Order>>>(Scope::everything(), &holder("ann")).await?;
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&claim), .. };
    let resize = Change { recorded, ..plan(Order::Resize) };
    let address = resize.address.clone();
    let result = Graph::new([resize], [])?
        .execute(&run, async |step| {
            step.change(&servers, &held, Update::Stop, None).await?;
            if recorded {
                let resized = step.change(&servers, &held, Update::Resize(2), None).await;
                assert_matches!(resized, Err(Failure::Effect(error)) if error.is_rejected());
            }
            environment.take_over(&Scope::everything()).await?;
            step.change(&servers, &held, Update::Start, None).await?;
            Ok::<_, TestError>(Outputs::default())
        })
        .await;
    assert_matches!(
        result.unfinished.get(&address),
        Some(Unfinished::Failed(TestError::Supplier(Failure::Change(errors::ChangeError { fault: errors::Fault::Unrecorded(source), .. }))))
            if matches!(source.get_ref().and_then(|cause| cause.downcast_ref()), Some(StateFailure::Ended { .. })),
        "{result:?}"
    );
    assert_eq!(servers.objects().into_iter().map(|found| found.observed).collect::<Vec<_>>(), [Server::new(1).updated(Update::Stop)]);
    Ok(())
}

#[rstest]
#[case::changed(Server::new(9), Outcome::Stale, 0)]
#[case::already_stopped(Server::new(9).updated(Update::Stop), Outcome::Stale, 0)]
#[case::already_resized(Server::new(2).updated(Update::Stop), Outcome::Completed, 0)]
#[case::unchanged(Server::new(1), Outcome::Completed, 2)]
#[tokio::test(start_paused = true)]
async fn only_the_reviewed_server_can_be_resized(#[case] live: Server, #[case] expected: Outcome, #[case] sent: usize) -> Result<(), TestError> {
    let (claim, servers) = (claim_state().await?, Servers::new(Idempotency::Name));
    let held = owned_server(&servers);
    servers.alter(&held.identity.id, |found| found.observed = live);
    let change = Change { observed: Some(Server::new(1)), ..plan(Order::Resize) };
    assert_eq!((execute(&claim, &servers, change, Some(&held), false).await?, servers.sent().len()), (expected, sent), "found {live:?}");
    Ok(())
}

#[rstest]
#[case::graceful_stop_has_no_effect(|server: Server, update: Update| Ok(if matches!(update, Update::Stop) { server } else { server.updated(update) }), 60..120)]
#[case::graceful_stop_refused(|server: Server, update: Update| if matches!(update, Update::Stop) { Err(Refusal::State("no agent answers")) } else { Ok(server.updated(update)) },
    0..1)]
#[tokio::test(start_paused = true)]
async fn forced_stop_runs_once_after_refusal_or_half_the_deadline(#[case] changed: fn(Server, Update) -> Result<Server, Refusal>, #[case] seconds: Range<u64>) -> Result<(), TestError> {
    let (claim, servers, began) = (claim_state().await?, Servers::new(Idempotency::Name).with_update(changed), Instant::now());
    let held = owned_server(&servers);
    let change = Change { within: Some(Duration::from_mins(2)), ..plan(Order::Resize) };
    assert_eq!(execute(&claim, &servers, change, Some(&held), false).await?, Outcome::Completed);
    let sent = servers.sent().into_iter().map(|at| at.duration_since(began).as_secs()).collect::<Vec<_>>();
    assert_matches!(sent.as_slice(), [0, forced, _] if seconds.contains(forced), "{seconds:?}");
    assert_eq!(servers.objects().iter().map(|found| found.observed).collect::<Vec<_>>(), [Server { size: 2, running: false }]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn creation_fails_after_the_server_disappears_during_polling() -> Result<(), TestError> {
    for reads in 2.. {
        let (claim, servers, began) = (claim_state().await?, Servers::new(Idempotency::Name), Instant::now());
        servers.set_outcome(Progress::Finished, true);
        servers.vanish_after(reads);
        let change = Change { within: Some(Duration::from_hours(1)), ..plan(Order::Create(1)) };
        let outcome = execute(&claim, &servers.delayed(Duration::ZERO, Duration::from_mins(1)), change, None, false).await?;
        let (elapsed, sent, current) = (began.elapsed(), servers.sent().len(), record(&claim));
        assert!((Duration::from_mins(2)..Duration::from_mins(7)).contains(&elapsed) || sent == 1 && current.current.is_some(), "missing after {reads} reads, reported after {elapsed:?}");
        if outcome == Outcome::Completed {
            assert!(reads > 3, "the object was ready after {reads} reads");
            break;
        }
        assert_eq!((outcome, sent, current.open().is_none()), (Outcome::Rejected, 1, true), "gone after {reads} reads");
    }
    Ok(())
}

#[rstest]
#[case::no_request(None, Duration::ZERO, Outcome::Withheld, 0)]
#[case::sent_order(Some(Fault::CrashAfter), Duration::ZERO, Outcome::Completed, 1)]
#[case::order_under_way(Some(Fault::CrashAfter), Duration::from_mins(1), Outcome::Underway, 1)]
#[case::lost_order(Some(Fault::CrashBefore), Duration::ZERO, Outcome::Unfinished, 1)]
#[tokio::test(start_paused = true)]
async fn settlement_records_visible_servers_without_resubmitting(#[case] fault: Option<Fault>, #[case] creation: Duration, #[case] expected: Outcome, #[case] sent: usize) -> Result<(), TestError> {
    let (claim, servers) = (claim_state().await?, Servers::new(Idempotency::Name).delayed(Duration::ZERO, creation));
    let create = plan(Order::Create(1));
    if let Some(fault) = fault {
        cut(fault, &claim, &servers, create.clone()).await?;
    }
    assert_eq!((execute(&claim, &servers, create, None, true).await?, servers.sent().len()), (expected, sent));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_abandoned_request_keeps_the_server_it_created_before_its_lost_change() -> Result<(), Box<dyn core::error::Error>> {
    let (claim, servers) = (claim_state().await?, Servers::new(Idempotency::None));
    let point = Fault::CrashBefore.at(1);
    let unreachable = servers.behind(&point);
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&claim), .. };
    let creating = Graph::new([plan(Order::Create(1))], [])?.execute(&run, async |step| {
        let (created, _) = step.create(&servers, 1).await?;
        step.change(&unreachable, &created, Update::Stop, None).await?;
        Ok::<_, TestError>(Outputs::default())
    });
    assert_matches!(point.run(creating).await, None);
    let mut abandoned = record(&claim);
    let request = abandoned.open().ok_or(TestError::Fixture)?.id;
    abandoned.abandon(request, "nothing stopped the server".to_owned())?;
    let kept = abandoned.abandoned.first().and_then(|left| Some((left.id, left.object()?.identity.clone())));
    assert_eq!((abandoned.open(), abandoned.basis(), kept), (None, None, servers.objects().pop().map(|found| (request, found.identity))));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_secret_kept_before_an_order_outlives_a_cut() -> Result<(), TestError> {
    let (claim, servers, issued) = (claim_state().await?, Servers::new(Idempotency::None), Cell::new(0_u32));
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&claim), .. };
    let attempt = async |supplier: &Servers| {
        let execution = Graph::new([plan(Order::Create(1))], [])?.execute(&run, async |step| {
            let key = match step.secrets().cloned().flatten() {
                Some(key) => key,
                None => {
                    issued.update(|count| count + 1);
                    let key = Secret::from(SecretString::from(format!("key {}", issued.get())));
                    step.keep_secrets(key.clone()).await?;
                    key
                }
            };
            step.create(supplier, 1).await?;
            Ok::<_, TestError>(Outputs::default().with_secrets(key))
        });
        Ok::<_, TestError>(execution.await)
    };
    let point = Fault::CrashAfter.at(1);
    assert_matches!(point.run(attempt(&servers.behind(&point))).await, None);
    let resumed = attempt(&servers).await?;
    let key = resumed.completed.get("server").and_then(|outputs| outputs.secrets.clone());
    assert_eq!((key, issued.get(), servers.objects().len()), (Some(Secret::from(SecretString::from("key 1"))), 1, 1), "{resumed:?}");
    Ok(())
}

#[tokio::test]
async fn a_request_that_only_kept_a_secret_gives_way_to_a_changed_declaration() -> Result<(), TestError> {
    let (claim, servers) = (claim_state().await?, Servers::new(Idempotency::None));
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&claim), .. };
    let keeping = Graph::new([plan(Order::Create(1))], [])?.execute(&run, async |step| {
        step.keep_secrets(Secret::from(SecretString::from("key"))).await?;
        Err(TestError::Fixture)
    });
    assert_matches!(keeping.await.unfinished.get("server"), Some(Unfinished::Failed(TestError::Fixture)));
    assert!(record(&claim).open().is_some_and(|open| open.secrets.is_some()));
    assert_eq!(execute(&claim, &servers, plan(Order::Create(2)), None, false).await?, Outcome::Completed);
    Ok(())
}

#[rstest]
#[case::expired_creation(Order::Create(1), Progress::Expired, 10)]
#[case::ineffective_resize(Order::Resize, Progress::Finished, 2)]
#[tokio::test(start_paused = true)]
async fn retries_respect_backoff_and_deadline(#[case] order: Order, #[case] progress: Progress, #[case] limit: usize) -> Result<(), TestError> {
    let (claim, servers, began) = (claim_state().await?, Servers::new(Idempotency::Name), Instant::now());
    let held = owned_server(&servers);
    servers.set_outcome(progress, false);
    let slow = servers.delayed(Duration::from_millis(100), Duration::ZERO);
    let change = Change { within: Some(Duration::from_mins(1)), ..plan(order) };
    assert_eq!(execute(&claim, &slow, change, Some(&held), false).await?, Outcome::Unfinished);
    let sent = servers.sent().into_iter().map(|at| at.duration_since(began)).collect::<Vec<_>>();
    assert!(sent.len() <= limit && sent.iter().all(|at| *at < Duration::from_mins(1)), "{sent:?}");
    Ok(())
}
