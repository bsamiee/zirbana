use core::num::NonZero;
use core::time::Duration;
use std::sync::Arc;

use jiff::SignedDuration;
use rstest::rstest;
use serde::Serialize;
use serde_json::json;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_accounts::{Owner, Progress, Recorded, Refusal, Replay};
use zirbana_faults::{Fault as Cut, Line};
use zirbana_provisioning::execution::{ChangeError, Execution, Failure, Fault, Outputs, Run};
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_provisioning::record::Record;
use zirbana_state::{Claim, Scope};
use zirbana_state_tests::{Memory, holder, over};

use crate::{Alteration, Cloud, Failed, Server, change};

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
    CreateThenResize,
    Adopt,
    Resize,
}

#[derive(Debug, Clone, Copy)]
enum History {
    Arrived,
    Lost,
    Unread,
    Refused,
}

// --- [FIXTURES] ------------------------------------------------------------------------

const OWNER: Uuid = Uuid::from_u128(7);

type Held = Claim<String, Record<String>>;

fn cloud(replay: Replay) -> Cloud { Cloud::new(replay, Server::made, Server::changed) }

fn placed(cloud: &Cloud) -> Recorded { cloud.place(Server::made(&1), Some(Owner::Request(OWNER))) }

fn wanted(act: Act) -> Change<String, Act> { change("server".to_owned(), Action::Create, act) }

fn record(claim: &Held) -> Record<String> { claim.state().get(&"server".to_owned()).cloned().unwrap_or_default() }

async fn claimed() -> Result<Held, Failed> { Ok(over(Memory::default()).claim(Scope::everything(), &holder("ann")).await?) }

async fn ordered(claim: &Held, cloud: &Cloud, wanted: Change<String, Act>, held: Option<&Recorded>, settles: bool) -> Result<Answer, Failed> {
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: claim.into(), settles, .. };
    let execution = Graph::new([wanted], claim.state().iter())?.execute(&run, async |step, act| {
        match (act, held) {
            (Act::Create(size), _) => drop(step.create(cloud, size).await?),
            (Act::CreateThenResize, _) => {
                let made = Recorded { identity: step.create(cloud, 1).await?.identity, owner: Some(step.request.id) };
                step.change(cloud, &made, Alteration::Resize(2), None).await?;
            }
            (Act::Adopt, Some(held)) => drop(step.adopt(cloud, &held.identity).await?),
            (Act::Resize, Some(held)) => {
                step.change(cloud, held, Alteration::Stop, Some(Alteration::Cut)).await?;
                step.change(cloud, held, Alteration::Resize(2), None).await?;
            }
            (Act::Adopt | Act::Resize, None) => return Err(Failed::Drawn),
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
#[case::an_answered_order_is_not_sent_again(History::Arrived, |change, _| change, Answer::Done, &[1])]
#[case::an_answered_order_that_another_plan_followed(History::Arrived, |change, _| Change { work: Act::Create(2), ..change }, Answer::Stale, &[1])]
#[case::a_plan_made_from_the_answered_order(History::Arrived, |change, basis| Change { work: Act::Create(2), basis, ..change }, Answer::Done, &[1, 2])]
#[case::a_lost_answer_is_found_by_its_request(History::Lost, |change, _| change, Answer::Done, &[1])]
#[case::a_lost_answer_holds_against_another_size(History::Lost, |change, _| Change { work: Act::Create(2), ..change }, Answer::Open, &[1])]
#[case::a_lost_answer_holds_against_another_account(History::Lost, |change, _| Change { scope: Some("other".to_owned()), ..change }, Answer::Open, &[1])]
#[case::what_was_never_sent_gives_way_to_a_corrected_plan(History::Unread, |change, _| Change { work: Act::Create(2), ..change }, Answer::Done, &[2])]
#[case::a_refused_order_goes_out_again(History::Refused, |change, _| change, Answer::Done, &[1])]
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
        History::Refused => {
            cloud.refuse_changes(Refusal::State("over its quota"));
            (cloud.clone(), Answer::Refused(Refusal::State("over its quota")))
        }
    };
    assert_eq!(ordered(&claim, &through, first.clone(), None, false).await?, met, "{history:?}");
    cloud.refuse_reads(None);
    cloud.refuse_changes(None);
    let next = next(first, record(&claim).basis());
    let is_carried = Graph::new([next.clone()], [])?.carries(&"server".to_owned(), &record(&claim));
    assert_eq!((ordered(&claim, &cloud, next, None, false).await?, is_carried), (want, want == Answer::Done), "a saved plan is accepted exactly when it can run");
    assert_eq!(cloud.objects().iter().map(|found| found.observed.size).collect::<Vec<_>>(), sizes);
    Ok(())
}

#[rstest]
#[case::an_unreadable_account_is_not_an_empty_one(Act::Create(1), |cloud: &Cloud| { cloud.refuse_reads(Refusal::State("closed")); None }, Answer::Refused(Refusal::State("closed")), 0, false)]
#[case::an_object_left_by_a_failed_order_stands(Act::Create(1), |cloud: &Cloud| { cloud.end_operations(Progress::Failed { reason: "no capacity".to_owned() }, true); None }, Answer::Rejected, 1, true)]
#[case::an_order_nobody_knows_any_more_is_left_to_its_owner(Act::Create(1), |cloud: &Cloud| { cloud.end_operations(Progress::Expired, false); None }, Answer::Unresolved, 1, false)]
#[case::an_order_that_waits_for_somebody_stays_open(Act::Create(1), |cloud: &Cloud| { cloud.end_operations(Progress::Awaiting("a signature".to_owned()), false); None }, Answer::Unfinished, 1, false)]
#[case::an_object_stands_when_a_later_call_of_its_change_is_refused(Act::CreateThenResize, |_: &Cloud| None, Answer::Refused(Refusal::State("it changes its size while it is stopped")), 1, true)]
#[case::adoption_marks_what_nobody_owns(Act::Adopt, |cloud: &Cloud| Some(cloud.place(Server::made(&1), None)), Answer::Done, 1, true)]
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

#[tokio::test(start_paused = true)]
async fn a_stronger_change_goes_out_after_half_the_time_of_a_step() -> Result<(), Failed> {
    let deaf = |held: &Server, change: &Alteration| if matches!(change, Alteration::Stop) { held.clone() } else { held.changed(change) };
    let (claim, cloud, began) = (claimed().await?, Cloud::new(Replay::Name, Server::made, deaf), Instant::now());
    let held = placed(&cloud);
    let change = Change { within: Some(SignedDuration::from_mins(2)), ..wanted(Act::Resize) };
    assert_eq!(ordered(&claim, &cloud, change, Some(&held), false).await?, Answer::Done);
    let sent = cloud.sent().into_iter().map(|at| at.duration_since(began)).collect::<Vec<_>>();
    assert!(matches!(sent.as_slice(), [stop, cut, _] if stop.is_zero() && (Duration::from_mins(1)..Duration::from_mins(2)).contains(cut)), "{sent:?}");
    assert_eq!(cloud.objects().iter().map(|found| found.observed.clone()).collect::<Vec<_>>(), [Server { size: 2, running: false }]);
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
#[case::a_change_that_does_nothing(Act::Resize, Progress::Finished, 1)]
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
