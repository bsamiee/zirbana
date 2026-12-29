use core::{assert_matches, num::NonZero, ops::Range, time::Duration};
use std::{collections::BTreeSet, sync::Arc};

use jiff::SignedDuration;
use rstest::rstest;
use serde::Serialize;
use serde_json::json;
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_accounts::{ObjectReference, Observation, Owner, Progress, Refusal, Replay, Supplier};
use zirbana_faults::{Broken, Fault, Line, sweep};
use zirbana_provisioning::errors::{self, Failure};
use zirbana_provisioning::execution::{Execution, Run};
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::{Claim, Scope, StateFailure};
use zirbana_state_tests::{Memory, holder, over};

use crate::servers::{Server, Servers, Update};
use crate::{TestError, change};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Completed,
    Withheld,
    Open,
    Stale,
    Unfinished,
    Underway,
    Unresolved,
    Rejected,
    Refused(Refusal),
    LostReply,
}

#[derive(Debug, Clone, Copy, Serialize)]
enum Order {
    Create(u32),
    CreateThenResize,
    ReplaceAndRemoveAbandoned,
    Adopt,
    AdoptThenResize,
    Resize,
}

#[derive(Debug, Clone, Copy)]
enum PriorRequest {
    Completed,
    LostReply,
    ReadRefused,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn owned_server(servers: &Servers) -> ObjectReference { servers.insert(Server::new(1), Some(Owner::Request(Uuid::from_u128(7)))) }

fn plan(order: Order) -> Change<String, Order> { change("server".to_owned(), Action::Create, order) }

fn record(claim: &Claim<String, Record<String>>) -> Record<String> { claim.state().get(&"server".to_owned()).cloned().unwrap_or_default() }

async fn claim_state() -> Result<Claim<String, Record<String>>, StateFailure> { over(Memory::default()).claim(Scope::everything(), &holder("ann")).await }

async fn execute(claim: &Claim<String, Record<String>>, servers: &Servers, plan: Change<String, Order>, held: Option<&ObjectReference>, settles: bool) -> Result<Outcome, TestError> {
    let supplier: &dyn Supplier<Server> = servers;
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(claim), settles, .. };
    let needs = plan.dependencies.keys().cloned().map(|address| change(address, Action::Keep, plan.work));
    let graph = Graph::new(needs.chain([plan.clone()]), claim.state().iter())?;
    let execution = graph.execute(&run, async |step, order| {
        match (order, held) {
            (Order::Create(size), _) => drop(step.create(servers, size).await?),
            (Order::CreateThenResize, _) => {
                let created = supplier.record(&step.create(servers, 1).await?, Some(step.request.id)).await.map_err(Failure::Effect)?;
                let resized = step.change(servers, &created, Update::Resize(2), None).await;
                let stopped = step.change(servers, &created, Update::Stop, None).await;
                resized.and(stopped)?;
            }
            (Order::ReplaceAndRemoveAbandoned, _) => {
                step.create(servers, 3).await?;
                for (owner, found) in step.abandoned(servers).await? {
                    step.remove(servers, &supplier.record(&found, Some(owner)).await.map_err(Failure::Effect)?).await?;
                }
            }
            (Order::Adopt, Some(held)) => drop(step.adopt(servers, &held.identity.id, None).await?),
            (Order::AdoptThenResize, Some(held)) => {
                let adopted = supplier.record(&step.adopt(servers, &held.identity.id, None).await?, Some(step.request.id)).await.map_err(Failure::Effect)?;
                step.change(servers, &adopted, Update::Resize(2), None).await?;
            }
            (Order::Resize, Some(held)) => {
                step.change(servers, held, Update::Stop, Some(Update::ForceStop)).await?;
                step.change(servers, held, Update::Resize(2), None).await?;
            }
            (Order::Adopt | Order::AdoptThenResize | Order::Resize, None) => return Err(TestError::Fixture),
        }
        Ok(Outputs::default())
    });
    let Execution { completed, mut failed, withheld } = execution.await;
    let failure = failed.remove(&plan.address);
    assert!(failed.is_empty(), "unexpected dependency failures: {failed:?}");
    match failure {
        None if withheld.contains_key(&plan.address) => Ok(Outcome::Withheld),
        None => completed.contains_key(&plan.address).then_some(Outcome::Completed).ok_or(TestError::Fixture),
        Some(TestError::Change(error) | TestError::Supplier(Failure::Change(error))) => match error.fault {
            errors::Fault::Stale => Ok(Outcome::Stale),
            errors::Fault::Open => Ok(Outcome::Open),
            errors::Fault::Unfinished(errors::Pending::Underway) => Ok(Outcome::Underway),
            errors::Fault::Unfinished(_) => Ok(Outcome::Unfinished),
            errors::Fault::Unresolved(_) => Ok(Outcome::Unresolved),
            errors::Fault::Rejected(_) => Ok(Outcome::Rejected),
            errors::Fault::Unrecorded(_) | errors::Fault::Unusable { .. } => Err(error.into()),
        },
        Some(TestError::Supplier(Failure::Effect(error))) if !error.is_rejected() => Ok(Outcome::LostReply),
        Some(TestError::Supplier(Failure::Effect(error))) => error.refusal().map(Outcome::Refused).ok_or_else(|| Failure::Effect(error).into()),
        Some(error) => Err(error),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::stale_basis(PriorRequest::Completed, |change, _| Change { work: Order::Create(2), ..change }, Outcome::Stale, &[1])]
#[case::current_basis(PriorRequest::Completed, |change, basis| Change { work: Order::Create(2), basis, ..change }, Outcome::Completed, &[1, 2])]
#[case::lost_reply_different_size(PriorRequest::LostReply, |change, _| Change { work: Order::Create(2), ..change }, Outcome::Open, &[1])]
#[case::lost_reply_different_account(PriorRequest::LostReply, |change, _| Change { scope: Some("other".to_owned()), ..change }, Outcome::Open, &[1])]
#[case::lost_reply_new_dependency(PriorRequest::LostReply, |change, _| Change { dependencies: [("network".to_owned(), BTreeSet::new())].into(), ..change }, Outcome::Open, &[1])]
#[case::completed_new_dependency(PriorRequest::Completed, |change, _| Change { dependencies: [("network".to_owned(), BTreeSet::new())].into(), ..change }, Outcome::Stale, &[1])]
#[case::keep_during_unanswered_order(PriorRequest::LostReply, |change, _| Change { action: Action::Keep, ..change }, Outcome::Open, &[1])]
#[case::unsent_request(PriorRequest::ReadRefused, |change, _| Change { work: Order::Create(2), ..change }, Outcome::Completed, &[2])]
#[tokio::test(start_paused = true)]
async fn a_new_plan_must_match_the_recorded_basis_and_any_open_request(
    #[case] prior: PriorRequest,
    #[case] next: fn(Change<String, Order>, Option<Uuid>) -> Change<String, Order>,
    #[case] expected: Outcome,
    #[case] sizes: &[u32],
) -> Result<(), TestError> {
    let (claim, servers, first) = (claim_state().await?, Servers::new(Replay::Mark), plan(Order::Create(1)));
    let (supplier, initial) = match prior {
        PriorRequest::Completed => (servers.clone(), Outcome::Completed),
        PriorRequest::LostReply => (servers.behind(&Arc::new(Line::new(Fault::Unanswered, 1))), Outcome::LostReply),
        PriorRequest::ReadRefused => {
            servers.refuse_reads(Some(Refusal::State("closed")));
            (servers.clone(), Outcome::Refused(Refusal::State("closed")))
        }
    };
    assert_eq!(execute(&claim, &supplier, first.clone(), None, false).await?, initial, "{prior:?}");
    servers.refuse_reads(None);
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
#[case::pending_approval(Order::Create(1), |servers: &Servers| { servers.set_outcome(Progress::Awaiting("a signature".to_owned()), false); None }, Outcome::Unfinished, 1, false)]
#[case::resize_refused_after_creation(Order::CreateThenResize, |_: &Servers| None, Outcome::Refused(Refusal::State("stop the server before resizing")), 2, true)]
#[case::unowned_server(Order::Adopt, |servers: &Servers| Some(servers.insert(Server::new(1), None)), Outcome::Completed, 1, true)]
#[case::resize_refused_after_adoption(Order::AdoptThenResize, |servers: &Servers| Some(servers.insert(Server::new(1), None)),
    Outcome::Refused(Refusal::State("stop the server before resizing")), 1, true)]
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
    #[case] has_basis: bool,
) -> Result<(), TestError> {
    let (claim, servers) = (claim_state().await?, Servers::new(Replay::Mark));
    let held = prepared(&servers);
    let outcome = execute(&claim, &servers, plan(order), held.as_ref(), false).await?;
    let recorded = record(&claim);
    let is_open = matches!(expected, Outcome::Unresolved | Outcome::Unfinished);
    assert_eq!((outcome, servers.sent().len(), recorded.basis().is_some(), recorded.open().is_some()), (expected, sent, has_basis, is_open), "{recorded:?}");
    let submitted = sent > 0 || matches!(order, Order::Adopt);
    assert_eq!(recorded.requests().count(), usize::from(submitted), "{recorded:?}");
    Ok(())
}

#[tokio::test]
async fn failed_adoption_stays_with_its_account_even_when_the_new_account_has_no_mark() -> Result<(), Box<dyn core::error::Error>> {
    let (claim, mut servers) = (claim_state().await?, Servers::new(Replay::Mark));
    servers.account = Some("production");
    let server = servers.insert(Server::new(1), None);
    let adoption = execute(&claim, &servers, plan(Order::AdoptThenResize), Some(&server), false).await?;
    assert_eq!(adoption, Outcome::Refused(Refusal::State("stop the server before resizing")));
    let recorded = record(&claim);
    let held = recorded.current.as_ref().ok_or(TestError::Fixture)?.object()?.ok_or(TestError::Fixture)?;
    assert_eq!((&held.identity, held.account.as_deref(), held.owner), (&server.identity, servers.account, recorded.basis()));
    let mut other = Servers::new(Replay::Mark);
    other.account = Some("development");
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&claim), .. };
    let release = Change { basis: recorded.basis(), ..change("server".to_owned(), Action::Read, ()) };
    let result = Graph::new([release], claim.state().iter())?
        .execute(&run, async |step, ()| {
            step.release(&other, &held).await?;
            Ok::<_, TestError>(Outputs::default())
        })
        .await;
    assert_matches!(result.failed.get("server"), Some(TestError::Supplier(Failure::Effect(error)))
        if error.refusal() == Some(Refusal::Invalid("the login in use is not known to reach that account")), "{result:?}");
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
    #[values(Fault::Unsent, Fault::Unanswered, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault,
) -> Result<(), Broken<TestError>> {
    sweep(fault, 1, async |line| {
        let (memory, servers) = (Memory::default(), Servers::new(Replay::Name));
        let environment = over(memory.clone());
        let acquire = async || environment.claim::<_, Record<String>>(Scope::everything(), &holder("ann")).await;
        let former = acquire().await?;
        servers.set_outcome(earlier.clone(), true);
        execute(&former, &servers, plan(Order::Create(1)), None, false).await?;
        let basis = record(&former).basis();
        former.release().await?;
        let replacing = |with| Change { action: Action::Replace, basis, ..plan(with) };
        servers.set_outcome(if matches!(order, Order::Create(_)) { Progress::Failed { reason: "no capacity".to_owned() } } else { Progress::Finished }, true);
        let interrupted = async { execute(&over(memory.behind(line)).claim(Scope::everything(), &holder("ann")).await?, &servers.behind(line), replacing(order), None, false).await };
        drop(line.until_killed(interrupted).await);
        sleep(environment.lease * 2).await;
        let claim = acquire().await?;
        let retry = execute(&claim, &servers, replacing(order), None, false).await?;
        assert_matches!(retry, Outcome::Rejected | Outcome::Refused(_), "{line}");
        let failed = record(&claim);
        let live = failed.live().map(|request| request.id).collect::<Vec<_>>();
        let owners = servers.objects().iter().filter_map(Observation::owning_request).collect::<BTreeSet<_>>();
        assert_eq!((failed.basis(), failed.open().is_some(), live.len(), live.into_iter().collect()), (basis, false, owners.len(), owners), "{line}: {failed:?}");
        servers.set_outcome(Progress::Finished, true);
        assert_eq!(execute(&claim, &servers, replacing(Order::ReplaceAndRemoveAbandoned), None, false).await?, Outcome::Completed, "{line}");
        let remaining = servers.objects().iter().map(|found| found.observed.size).collect::<Vec<_>>();
        let current = record(&claim);
        assert_eq!((current.abandoned.len(), remaining.as_slice()), (0, sizes), "{line}: {current:?}");
        Ok(())
    })
    .await
    .map(drop)
}

#[rstest]
#[case::after_rejection(true)]
#[case::unrecorded(false)]
#[tokio::test]
async fn takeover_prevents_the_former_worker_from_restarting_the_server(#[case] recorded: bool) -> Result<(), TestError> {
    let servers = Servers::new(Replay::Name).with_update(|server, update| match update {
        Update::Resize(_) => Err(Refusal::State("no capacity")),
        _ => Ok(server.updated(update)),
    });
    let held = owned_server(&servers);
    let environment = over(Memory::default());
    let claim = environment.claim::<String, Record<String>>(Scope::everything(), &holder("ann")).await?;
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&claim), .. };
    let resize = Change { recorded, ..plan(Order::Resize) };
    let address = resize.address.clone();
    let result = Graph::new([resize], [])?
        .execute(&run, async |step, _| {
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
        result.failed.get(&address),
        Some(TestError::Supplier(Failure::Change(errors::ChangeError { fault: errors::Fault::Unrecorded(source), .. })))
            if matches!(source.downcast_ref(), Some(StateFailure::Ended { .. })),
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
    let (claim, servers) = (claim_state().await?, Servers::new(Replay::Name));
    let held = owned_server(&servers);
    servers.alter(&held.identity.id, |found| found.observed = live);
    let change = Change { observed: Some(json!(Server::new(1))), ..plan(Order::Resize) };
    assert_eq!((execute(&claim, &servers, change, Some(&held), false).await?, servers.sent().len()), (expected, sent), "found {live:?}");
    Ok(())
}

#[rstest]
#[case::graceful_stop_has_no_effect(|server: Server, update: Update| Ok(if matches!(update, Update::Stop) { server } else { server.updated(update) }), 60..120)]
#[case::graceful_stop_refused(|server: Server, update: Update| if matches!(update, Update::Stop) { Err(Refusal::State("no agent answers")) } else { Ok(server.updated(update)) },
    0..1)]
#[tokio::test(start_paused = true)]
async fn forced_stop_runs_once_after_refusal_or_half_the_deadline(#[case] changed: fn(Server, Update) -> Result<Server, Refusal>, #[case] seconds: Range<u64>) -> Result<(), TestError> {
    let (claim, servers, began) = (claim_state().await?, Servers::new(Replay::Name).with_update(changed), Instant::now());
    let held = owned_server(&servers);
    let change = Change { within: Some(SignedDuration::from_mins(2)), ..plan(Order::Resize) };
    assert_eq!(execute(&claim, &servers, change, Some(&held), false).await?, Outcome::Completed);
    let sent = servers.sent().into_iter().map(|at| at.duration_since(began).as_secs()).collect::<Vec<_>>();
    assert_matches!(sent.as_slice(), [0, forced, _] if seconds.contains(forced), "{seconds:?}");
    assert_eq!(servers.objects().iter().map(|found| found.observed).collect::<Vec<_>>(), [Server { size: 2, running: false }]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn creation_fails_after_the_server_disappears_during_polling() -> Result<(), TestError> {
    for reads in 2.. {
        let (claim, servers, began) = (claim_state().await?, Servers::new(Replay::Name), Instant::now());
        servers.set_outcome(Progress::Finished, true);
        servers.vanish_after(reads);
        let change = Change { within: Some(SignedDuration::from_hours(1)), ..plan(Order::Create(1)) };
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
#[case::lost_reply(Some(Fault::Unanswered), Duration::ZERO, Outcome::Completed, 1)]
#[case::lost_reply_during_creation(Some(Fault::Unanswered), Duration::from_mins(1), Outcome::Underway, 1)]
#[case::unsent_request(Some(Fault::Unsent), Duration::ZERO, Outcome::Unfinished, 1)]
#[tokio::test(start_paused = true)]
async fn settlement_records_visible_servers_without_resubmitting(#[case] cut: Option<Fault>, #[case] creation: Duration, #[case] expected: Outcome, #[case] sent: usize) -> Result<(), TestError> {
    let (claim, servers) = (claim_state().await?, Servers::new(Replay::Name).delayed(Duration::ZERO, creation));
    let create = plan(Order::Create(1));
    if let Some(cut) = cut {
        assert_eq!(execute(&claim, &servers.behind(&Arc::new(Line::new(cut, 1))), create.clone(), None, false).await?, Outcome::LostReply);
    }
    assert_eq!((execute(&claim, &servers, create, None, true).await?, servers.sent().len()), (expected, sent));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_abandoned_request_keeps_the_server_it_created_before_its_lost_change() -> Result<(), Box<dyn core::error::Error>> {
    let (claim, servers) = (claim_state().await?, Servers::new(Replay::Mark));
    let (supplier, unreachable): (&dyn Supplier<Server>, _) = (&servers, servers.behind(&Arc::new(Line::new(Fault::Unsent, 1))));
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&claim), .. };
    let creating = Graph::new([plan(Order::Create(1))], [])?.execute(&run, async |step, _| {
        let created = supplier.record(&step.create(&servers, 1).await?, Some(step.request.id)).await.map_err(Failure::Effect)?;
        step.change(&unreachable, &created, Update::Stop, None).await?;
        Ok::<_, TestError>(Outputs::default())
    });
    assert_eq!(creating.await.failed.len(), 1);
    let mut abandoned = record(&claim);
    let request = abandoned.open().ok_or(TestError::Fixture)?.id;
    abandoned.abandon(request, "nothing stopped the server".to_owned())?;
    let kept = abandoned.current.as_ref().map(Request::object).transpose()?.flatten().map(|object| object.identity);
    assert_eq!((abandoned.open(), abandoned.basis(), kept), (None, Some(request), servers.objects().pop().map(|found| found.identity)));
    Ok(())
}

#[rstest]
#[case::expired_creation(Order::Create(1), Progress::Expired, 10)]
#[case::ineffective_resize(Order::Resize, Progress::Finished, 2)]
#[tokio::test(start_paused = true)]
async fn retries_respect_backoff_and_deadline(#[case] order: Order, #[case] progress: Progress, #[case] limit: usize) -> Result<(), TestError> {
    let (claim, servers, began) = (claim_state().await?, Servers::new(Replay::Name), Instant::now());
    let held = owned_server(&servers);
    servers.set_outcome(progress, false);
    let slow = servers.delayed(Duration::from_millis(100), Duration::ZERO);
    let change = Change { within: Some(SignedDuration::from_mins(1)), ..plan(order) };
    assert_eq!(execute(&claim, &slow, change, Some(&held), false).await?, Outcome::Unfinished);
    let sent = servers.sent().into_iter().map(|at| at.duration_since(began)).collect::<Vec<_>>();
    assert!(sent.len() <= limit && sent.iter().all(|at| *at < Duration::from_mins(1)), "{sent:?}");
    Ok(())
}
