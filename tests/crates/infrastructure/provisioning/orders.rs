use core::num::NonZero;
use core::ops::Range;
use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::Arc;

use jiff::SignedDuration;
use rstest::rstest;
use serde::Serialize;
use serde_json::json;
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_accounts::{Observation, Owner, Progress, Recorded, Refusal, Replay};
use zirbana_faults::{Broken, Fault as Cut, Line, sweep};
use zirbana_provisioning::execution::{ChangeError, Execution, Failure, Fault, Outputs, Run};
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::{Claim, Scope};
use zirbana_state_tests::{Memory, holder, over};

use crate::{Alteration, Cloud, Failed, Server, Servers, change, cloud};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    Done,
    Withheld,
    Open,
    Stale,
    Unfinished,
    Unresolved,
    Rejected,
    Refused(Refusal),
    Lost,
}

#[derive(Debug, Clone, Copy, Serialize)]
enum Act {
    Create(u32),
    CreateOrAnother,
    CreateThenResize,
    CreateAndClear(u32),
    Adopt,
    AdoptThenResize,
    Resize,
}

#[derive(Debug, Clone, Copy)]
enum History {
    Arrived,
    Lost,
    Unread,
}

// --- [FIXTURES] ------------------------------------------------------------------------

const OWNER: Uuid = Uuid::from_u128(7);

type Held = Claim<String, Record<String>>;

fn placed(cloud: &Cloud) -> Recorded { cloud.place(Server::made(1), Some(Owner::Request(OWNER))) }

fn wanted(act: Act) -> Change<String, Act> { change("server".to_owned(), Action::Create, act) }

fn record(claim: &Held) -> Record<String> { claim.state().get(&"server".to_owned()).cloned().unwrap_or_default() }

fn ids<'record>(requests: impl IntoIterator<Item = &'record Request<String>>) -> BTreeSet<Uuid> { requests.into_iter().map(|request| request.id).collect() }

fn owners(cloud: &Cloud) -> BTreeSet<Uuid> { cloud.objects().iter().filter_map(Observation::owning_request).collect() }

async fn claimed() -> Result<Held, Failed> { Ok(over(Memory::default()).claim(Scope::everything(), &holder("ann")).await?) }

async fn ordered(claim: &Held, cloud: &Cloud, wanted: Change<String, Act>, held: Option<&Recorded>, settles: bool) -> Result<Answer, Failed> {
    let (run, cloud) = (Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: claim.into(), settles, .. }, &Servers(cloud.clone()));
    let execution = Graph::new([wanted], claim.state().iter())?.execute(&run, async |step, act| {
        match (act, held) {
            (Act::Create(size), _) => drop(step.create(cloud, size).await?),
            (Act::CreateOrAnother, _) => match step.create(cloud, 1).await {
                Ok(_) => (),
                Err(_) => drop(step.create(cloud, 2).await?),
            },
            (Act::CreateThenResize, _) => {
                let made = Recorded { identity: step.create(cloud, 1).await?.identity, owner: Some(step.request.id) };
                let resized = step.change(cloud, &made, Alteration::Resize(2), None).await;
                if step.request.outcome.is_some() {
                    step.change(cloud, &made, Alteration::Stop, None).await?;
                }
                resized?;
            }
            (Act::CreateAndClear(size), _) => {
                step.create(cloud, size).await?;
                for left in step.take_left()? {
                    step.remove(cloud, &left).await?;
                }
            }
            (Act::Adopt, Some(held)) => drop(step.adopt(cloud, &held.identity).await?),
            (Act::AdoptThenResize, Some(held)) => {
                let taken = Recorded { identity: step.adopt(cloud, &held.identity).await?.identity, owner: Some(step.request.id) };
                step.change(cloud, &taken, Alteration::Resize(2), None).await?;
            }
            (Act::Resize, Some(held)) => {
                step.change(cloud, held, Alteration::Stop, Some(Alteration::Cut)).await?;
                step.change(cloud, held, Alteration::Resize(2), None).await?;
            }
            (Act::Adopt | Act::AdoptThenResize | Act::Resize, None) => return Err(Failed::Drawn),
        }
        Ok(Outputs::default())
    });
    let Execution { completed, mut failed, .. } = execution.await;
    let fault = match failed.pop_first().map(|(_, failure)| failure) {
        None => return Ok(if completed.is_empty() { Answer::Withheld } else { Answer::Done }),
        Some(Failed::Change(error) | Failed::Supplier(Failure::Change(error))) => error.fault,
        Some(Failed::Supplier(Failure::Effect(error))) => return Ok(error.refusal().filter(|_| error.rejected()).map_or(Answer::Lost, Answer::Refused)),
        Some(other) => return Err(other),
    };
    match fault {
        Fault::Stale => Ok(Answer::Stale),
        Fault::Open => Ok(Answer::Open),
        Fault::Unfinished(_) => Ok(Answer::Unfinished),
        Fault::Unresolved(_) => Ok(Answer::Unresolved),
        Fault::Rejected(_) => Ok(Answer::Rejected),
        fault @ (Fault::Unrecorded(_) | Fault::Unusable { .. }) => Err(ChangeError { address: "server".to_owned(), request: None, fault }.into()),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::an_answered_order_that_another_plan_followed(History::Arrived, |change, _| Change { work: Act::Create(2), ..change }, Answer::Stale, &[1])]
#[case::a_plan_made_from_the_answered_order(History::Arrived, |change, basis| Change { work: Act::Create(2), basis, ..change }, Answer::Done, &[1, 2])]
#[case::a_lost_answer_holds_against_another_size(History::Lost, |change, _| Change { work: Act::Create(2), ..change }, Answer::Open, &[1])]
#[case::a_lost_answer_holds_against_another_account(History::Lost, |change, _| Change { scope: Some("other".to_owned()), ..change }, Answer::Open, &[1])]
#[case::what_was_never_sent_gives_way_to_a_corrected_plan(History::Unread, |change, _| Change { work: Act::Create(2), ..change }, Answer::Done, &[2])]
#[tokio::test(start_paused = true)]
async fn the_next_plan_continues_replaces_or_respects_the_last_order(
    #[case] history: History,
    #[case] next: fn(Change<String, Act>, Option<Uuid>) -> Change<String, Act>,
    #[case] want: Answer,
    #[case] sizes: &[u32],
) -> Result<(), Failed> {
    let (claim, cloud, first) = (claimed().await?, cloud(Replay::Mark), wanted(Act::Create(1)));
    let (through, met) = match history {
        History::Arrived => (cloud.clone(), Answer::Done),
        History::Lost => (cloud.behind(&Arc::new(Line::new(Cut::Unanswered, 1))), Answer::Lost),
        History::Unread => {
            cloud.refuse_reads(Refusal::State("closed"));
            (cloud.clone(), Answer::Refused(Refusal::State("closed")))
        }
    };
    assert_eq!(ordered(&claim, &through, first.clone(), None, false).await?, met, "{history:?}");
    cloud.refuse_reads(None);
    let next = next(first, record(&claim).basis());
    let is_carried = Graph::new([next.clone()], [])?.carries(&"server".to_owned(), &record(&claim));
    assert_eq!((ordered(&claim, &cloud, next, None, false).await?, is_carried), (want, want == Answer::Done), "a saved plan is accepted exactly when it can run");
    assert_eq!(cloud.objects().iter().map(|found| found.observed.size).collect::<Vec<_>>(), sizes);
    Ok(())
}

#[rstest]
#[case::an_unreadable_account_is_not_an_empty_one(Act::Create(1), |cloud: &Cloud| { cloud.refuse_reads(Refusal::State("closed")); None }, Answer::Refused(Refusal::State("closed")), 0, false)]
#[case::an_object_left_by_a_failed_order_stands(Act::Create(1), |cloud: &Cloud| { cloud.end_operations(Progress::Failed { reason: "no capacity".to_owned() }, true); None }, Answer::Rejected, 1, true)]
#[case::a_failed_order_makes_way_for_no_other_in_its_request(Act::CreateOrAnother, |cloud: &Cloud| { cloud.end_operations(Progress::Failed { reason: "no capacity".to_owned() }, true); None }, Answer::Rejected, 1, true)]
#[case::an_order_nobody_knows_any_more_is_left_to_its_owner(Act::Create(1), |cloud: &Cloud| { cloud.end_operations(Progress::Expired, false); None }, Answer::Unresolved, 1, false)]
#[case::an_order_that_waits_for_somebody_stays_open(Act::Create(1), |cloud: &Cloud| { cloud.end_operations(Progress::Awaiting("a signature".to_owned()), false); None }, Answer::Unfinished, 1, false)]
#[case::an_object_stands_when_a_later_call_of_its_change_is_refused(Act::CreateThenResize, |_: &Cloud| None, Answer::Refused(Refusal::State("it changes its size while it is stopped")), 2, true)]
#[case::an_adopted_object_stands_when_a_later_call_of_its_change_is_refused(Act::AdoptThenResize, |cloud: &Cloud| Some(cloud.place(Server::made(1), None)), Answer::Refused(Refusal::State("it changes its size while it is stopped")), 1, true)]
#[case::adoption_marks_what_nobody_owns(Act::Adopt, |cloud: &Cloud| Some(cloud.place(Server::made(1), None)), Answer::Done, 1, true)]
#[case::adoption_leaves_what_another_owns(Act::Adopt, |cloud: &Cloud| Some(placed(cloud)), Answer::Refused(Refusal::Foreign), 0, false)]
#[case::a_change_leaves_what_took_the_place_of_its_object(Act::Resize, |cloud: &Cloud| { let held = placed(cloud); cloud.alter(&held.identity.id, |found| found.identity.immutable.push('2')); Some(held) }, Answer::Refused(Refusal::Replaced), 0, false)]
#[case::a_change_leaves_what_another_took_over(Act::Resize, |cloud: &Cloud| { let held = placed(cloud); cloud.alter(&held.identity.id, |found| found.owner = Some(Owner::Request(Uuid::nil()))); Some(held) }, Answer::Refused(Refusal::Foreign), 0, false)]
#[tokio::test(start_paused = true)]
async fn a_change_ends_as_its_supplier_answers_and_records_what_stands(
    #[case] act: Act,
    #[case] prepared: fn(&Cloud) -> Option<Recorded>,
    #[case] want: Answer,
    #[case] sent: usize,
    #[case] stands: bool,
) -> Result<(), Failed> {
    let (claim, cloud) = (claimed().await?, cloud(Replay::Mark));
    let held = prepared(&cloud);
    let answer = ordered(&claim, &cloud, wanted(act), held.as_ref(), false).await?;
    let recorded = record(&claim);
    let is_open = matches!(want, Answer::Unresolved | Answer::Unfinished);
    assert_eq!((answer, cloud.sent().len(), recorded.basis().is_some(), recorded.open().is_some()), (want, sent, stands, is_open), "{recorded:?}");
    Ok(())
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_replacement_that_fails_keeps_both_objects_on_record_and_gives_way_to_a_corrected_plan_wherever_its_run_was_cut(
    #[values(Act::Create(2), Act::CreateThenResize)] act: Act,
    #[values(Cut::Unsent, Cut::Unanswered, Cut::KilledBefore, Cut::KilledAfter)] fault: Cut,
) -> Result<(), Broken<Failed>> {
    sweep(fault, 1, async |line| {
        let (memory, cloud) = (Memory::default(), cloud(Replay::Name));
        let environment = over(memory.clone());
        let claimed = async || environment.claim::<_, Record<String>>(Scope::everything(), &holder("ann")).await;
        let replacing = |by, basis| Change { action: Action::Replace, basis, ..wanted(by) };
        let standing = claimed().await?;
        assert_eq!(ordered(&standing, &cloud, wanted(Act::Create(1)), None, false).await?, Answer::Done);
        let (first, before) = (record(&standing), cloud.objects());
        standing.release().await?;
        if matches!(act, Act::Create(_)) {
            cloud.end_operations(Progress::Failed { reason: "no capacity".to_owned() }, true);
        }
        let cut = async { ordered(&over(memory.behind(line)).claim(Scope::everything(), &holder("ann")).await?, &cloud.behind(line), replacing(act, first.basis()), None, false).await };
        drop(line.until_killed(cut).await);
        sleep(environment.lease * 2).await;
        let claim = claimed().await?;
        let again = ordered(&claim, &cloud, replacing(act, first.basis()), None, false).await?;
        assert!(matches!(again, Answer::Rejected | Answer::Refused(_) | Answer::Stale), "{line}: {again:?}");
        let failed = record(&claim);
        let left = ids(failed.left());
        assert_eq!((failed.outputs(), failed.open().is_none(), left.len(), ids(failed.live())), (first.outputs(), true, 1, owners(&cloud)), "{line}: {failed:?}");
        assert!(cloud.objects().starts_with(&before), "{line}: the object that stood is as it was");
        cloud.end_operations(Progress::Finished, true);
        assert_eq!(ordered(&claim, &cloud, replacing(Act::Create(3), failed.basis()), None, false).await?, Answer::Done, "{line}");
        let corrected = record(&claim);
        assert_eq!((ids(corrected.left()), corrected.outputs().is_some()), (left.clone(), true), "{line}: a change that takes over nothing leaves the failed object on record");
        assert_eq!(ordered(&claim, &cloud, replacing(Act::CreateAndClear(4), corrected.basis()), None, false).await?, Answer::Done, "{line}");
        assert_eq!((record(&claim).left().count(), owners(&cloud).is_disjoint(&left)), (0, true), "{line}: {:?}", record(&claim));
        Ok(())
    })
    .await
    .map(drop)
}

#[tokio::test(start_paused = true)]
async fn nothing_is_sent_to_an_object_that_changed_since_the_review() -> Result<(), Failed> {
    for (reviewed, want, sent) in [(json!({"size": 9, "running": true}), Answer::Stale, 0), (json!({"size": 1, "running": true}), Answer::Done, 2)] {
        let (claim, cloud) = (claimed().await?, cloud(Replay::Name));
        let held = placed(&cloud);
        let change = Change { observed: Some(reviewed.clone()), ..wanted(Act::Resize) };
        assert_eq!((ordered(&claim, &cloud, change, Some(&held), false).await?, cloud.sent().len()), (want, sent), "reviewed as {reviewed}");
    }
    Ok(())
}

#[rstest]
#[case::after_half_the_time_when_the_first_does_nothing(|held: &Server, change: &Alteration| Ok(if matches!(change, Alteration::Stop) { held.clone() } else { held.changed(*change) }), 60..120)]
#[case::at_once_when_the_first_is_refused(|held: &Server, change: &Alteration| if matches!(change, Alteration::Stop) { Err(Refusal::State("no agent answers")) } else { Ok(held.changed(*change)) }, 0..1)]
#[tokio::test(start_paused = true)]
async fn the_stronger_form_of_a_change_goes_out_once(#[case] changed: fn(&Server, &Alteration) -> Result<Server, Refusal>, #[case] seconds: Range<u64>) -> Result<(), Failed> {
    let (claim, cloud, began) = (claimed().await?, Cloud::new(Replay::Name, Server::made, changed), Instant::now());
    let held = placed(&cloud);
    let change = Change { within: Some(SignedDuration::from_mins(2)), ..wanted(Act::Resize) };
    assert_eq!(ordered(&claim, &cloud, change, Some(&held), false).await?, Answer::Done);
    let sent = cloud.sent().into_iter().map(|at| at.duration_since(began).as_secs()).collect::<Vec<_>>();
    assert!(matches!(sent.as_slice(), [0, stronger, _] if seconds.contains(stronger)), "{sent:?}");
    assert_eq!(cloud.objects().iter().map(|found| found.observed.clone()).collect::<Vec<_>>(), [Server { size: 2, running: false }]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_order_whose_object_vanishes_after_any_look_fails_long_before_its_time() -> Result<(), Failed> {
    for looks in 2.. {
        let (claim, cloud, began) = (claimed().await?, cloud(Replay::Name), Instant::now());
        cloud.end_operations(Progress::Finished, true);
        cloud.vanish_after(looks);
        let change = Change { within: Some(SignedDuration::from_hours(1)), ..wanted(Act::Create(1)) };
        let answer = ordered(&claim, &cloud.slowed(Duration::ZERO, Duration::from_mins(1)), change, None, false).await?;
        assert!(began.elapsed() < Duration::from_mins(2), "gone after {looks} looks and told after {:?}", began.elapsed());
        if answer == Answer::Done {
            assert!(looks > 3, "the object was ready after {looks} looks");
            break;
        }
        assert_eq!((answer, cloud.sent().len(), record(&claim).open().is_none()), (Answer::Rejected, 1, true), "gone after {looks} looks");
    }
    Ok(())
}

#[rstest]
#[case::nothing_recorded(None, Answer::Withheld, 0)]
#[case::an_order_that_shows(Some(Cut::Unanswered), Answer::Done, 1)]
#[case::an_order_that_does_not_show(Some(Cut::Unsent), Answer::Unfinished, 1)]
#[tokio::test(start_paused = true)]
async fn a_run_that_settles_records_what_shows_and_sends_nothing(#[case] cut: Option<Cut>, #[case] want: Answer, #[case] sent: usize) -> Result<(), Failed> {
    let (claim, cloud) = (claimed().await?, cloud(Replay::Name));
    if let Some(cut) = cut {
        assert_eq!(ordered(&claim, &cloud.behind(&Arc::new(Line::new(cut, 1))), wanted(Act::Create(1)), None, false).await?, Answer::Lost);
    }
    assert_eq!((ordered(&claim, &cloud, wanted(Act::Create(1)), None, true).await?, cloud.sent().len()), (want, sent));
    Ok(())
}

#[rstest]
#[case::an_order_known_by_its_name(Act::Create(1), Progress::Expired, 10)]
#[case::a_change_that_does_nothing(Act::Resize, Progress::Finished, 2)]
#[tokio::test(start_paused = true)]
async fn an_order_without_effect_is_not_repeated_in_a_rush_and_never_after_the_time_of_its_change(#[case] act: Act, #[case] fate: Progress, #[case] most: usize) -> Result<(), Failed> {
    let (claim, cloud, began) = (claimed().await?, cloud(Replay::Name), Instant::now());
    let held = placed(&cloud);
    cloud.end_operations(fate, false);
    let slow = cloud.slowed(Duration::from_millis(100), Duration::ZERO);
    let change = Change { within: Some(SignedDuration::from_mins(1)), ..wanted(act) };
    assert_eq!(ordered(&claim, &slow, change, Some(&held), false).await?, Answer::Unfinished);
    let sent = cloud.sent().into_iter().map(|at| at.duration_since(began)).collect::<Vec<_>>();
    assert!(sent.len() <= most && sent.iter().all(|at| *at < Duration::from_mins(1)), "{sent:?}");
    Ok(())
}
