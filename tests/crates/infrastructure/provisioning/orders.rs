use core::{cell::Cell, error::Error, iter, ops::Range, time::Duration};
use std::collections::BTreeSet;

use rstest::rstest;
use secrecy::SecretString;
use tokio::time::{Instant, sleep};
use uuid::Uuid;
use zirbana_accounts::{Guarantees, Idempotency, Identity, ObjectReference, Observation, Owner, Ownership, Refusal};
use zirbana_faults::{Failpoint, Fault};
use zirbana_provisioning::errors::{Failure, Pending};
use zirbana_provisioning::execution::Finding;
use zirbana_provisioning::graph::{Action, Change, Conflict, Graph};
use zirbana_provisioning::outputs::{Outputs, Secret};
use zirbana_provisioning::record::{Record, Request, Waiting};
use zirbana_provisioning::resources::Resources;
use zirbana_provisioning::supplier::Origin;
use zirbana_state::{Scope, StateFailure};
use zirbana_state_tests::holder;

use crate::procedures::Stage;
use crate::run;
use crate::servers::{Answer, NO_CAPACITY, PROVIDER, SIGNATURE, Server, Servers, lost};
use crate::site::{CREATE, Call, HOUR, MINUTE, Machines, Outcome, Site, Work, address};

// --- [VALUES] --------------------------------------------------------------------------

const ENTER: Call = Call::Enter(Stage::Ordering { offer: 1 });
const NO_ROOM: Outcome = Outcome::Refused(Some(Refusal::State(NO_CAPACITY)));

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hold {
    Managed,
    Unmarked,
    Left,
    Ordered,
    Nothing,
}

enum Event {
    Answer(Answer),
    Limit(u32),
    Insert(Option<Owner>),
    Alter(fn(&mut Observation<Server>)),
    Wait(Duration),
    Cut(Work, Fault, usize),
    Apply(Work, Option<Finding>, Outcome),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn hold(record: &Record<Machines>, found: &Observation<Server>) -> Hold {
    let is_left = record.abandoned.iter().filter_map(Request::object).any(|object| object.identity == found.identity);
    match record.outputs().and_then(Machines::object).filter(|object| object.identity == found.identity) {
        Some(object) if object.owner.is_some() && object.owner == found.owning_request() => Hold::Managed,
        Some(_) => Hold::Unmarked,
        None if is_left => Hold::Left,
        None if record.open().is_some_and(|open| open.claims_supplier(PROVIDER, None, found)) => Hold::Ordered,
        None => Hold::Nothing,
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn cut(work: impl Into<Work>, fault: Fault, call: usize) -> Event { Event::Cut(work.into(), fault, call) }
fn apply(work: impl Into<Work>, outcome: Outcome) -> Event { Event::Apply(work.into(), None, outcome) }
fn settle(work: impl Into<Work>, finding: Finding, outcome: Outcome) -> Event { Event::Apply(work.into(), Some(finding), outcome) }

fn adopt(id: &str) -> Call { Call::Obtain(Origin::Adopt { id: id.to_owned(), mark: None }) }
fn existing(id: &str) -> Call { Call::Obtain(Origin::Existing(id.to_owned())) }

fn rejected(reason: &str) -> Outcome { Outcome::Rejected(reason.to_owned()) }
fn abandoned(failure: Option<&str>) -> Outcome { Outcome::Abandoned(vec![("object-1".to_owned(), failure.map(str::to_owned))]) }
fn awaiting(reason: &str) -> Outcome { Outcome::Pending(Pending::Awaiting(reason.to_owned())) }

fn nothing(reason: &str) -> Finding { Finding::Nothing(reason.to_owned()) }
fn secret(key: &str) -> Secret { Secret::from(SecretString::from(key)) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ADMISSION]

#[rstest]
#[case::another_size_than_the_former_basis_had(Answer::Done, |change, _| Change { work: Work::from([Call::Create(2)]), ..change }, "disk-7", Outcome::Stale)]
#[case::another_size_on_the_present_basis(Answer::Done, |change, basis| Change { work: Work::from([Call::Create(2)]), basis, ..change }, "disk-7", Outcome::Completed)]
#[case::another_dependency_than_the_former_basis_had(Answer::Done, |change, _| Change { dependencies: [("network".to_owned(), BTreeSet::new())].into(), ..change }, "disk-7", Outcome::Stale)]
#[case::the_disk_that_an_open_request_needs_grew(Answer::Awaiting(MINUTE), |change, _| change, "disk-7", Outcome::Completed)]
#[case::another_size_than_an_open_order(Answer::Awaiting(MINUTE), |change, _| Change { work: Work::from([Call::Create(2)]), ..change }, "disk-7", Outcome::Open)]
#[case::another_account_than_an_open_order(Answer::Awaiting(MINUTE), |change, _| Change { scope: Some("other".to_owned()), ..change }, "disk-7", Outcome::Open)]
#[case::nothing_to_change_during_an_open_order(Answer::Awaiting(MINUTE), |change, _| Change { action: Action::Keep, ..change }, "disk-7", Outcome::Open)]
#[case::another_dependency_than_an_open_order(Answer::Awaiting(MINUTE), |change, _| Change { dependencies: [("network".to_owned(), BTreeSet::new())].into(), ..change }, "disk-7", Outcome::Open)]
#[case::another_dependency_where_the_order_may_be_replaced(Answer::Awaiting(MINUTE),
    |change, _| Change { conflict: Conflict::Supersede, dependencies: [("network".to_owned(), BTreeSet::new())].into(), ..change }, "disk-7", Outcome::Completed)]
#[case::another_disk_where_the_order_may_be_replaced(Answer::Awaiting(MINUTE), |change, _| Change { conflict: Conflict::Supersede, ..change }, "disk-8", Outcome::Open)]
#[case::another_disk_than_a_request_without_an_order(Answer::Refused, |change, _| change, "disk-8", Outcome::Open)]
#[case::another_disk_where_that_request_may_be_replaced(Answer::Refused, |change, _| Change { conflict: Conflict::Supersede, ..change }, "disk-8", Outcome::Completed)]
#[tokio::test(start_paused = true)]
async fn a_plan_must_match_the_recorded_basis_and_the_open_request(
    #[case] answer: Answer,
    #[case] edit: fn(Change<Machines>, Option<Uuid>) -> Change<Machines>,
    #[case] disk: &str,
    #[case] expected: Outcome,
) -> Result<(), Box<dyn Error>> {
    let site = Site::new(Guarantees { .. });
    let (environment, ann, producer) = (site.environment(), holder("ann"), "disk".to_owned());
    let claim = environment.claim::<String, Record<Machines>>(Scope::everything(), &ann).await?;
    let record = || claim.state().get(&address()).cloned().unwrap_or_default();
    let release = async |disk: &str, gigabytes: u32, edit: fn(Change<Machines>, Option<Uuid>) -> Change<Machines>| {
        let (state, run) = (claim.state(), run(Some(&claim)));
        let producing = Change::over(state.get(&producer), producer.clone(), Action::Update, [Call::Create(gigabytes)].into());
        let consuming = Change { inputs: [producer.clone()].into(), ..Change::over(None, address(), Action::Create, [ENTER, CREATE].into()) };
        let network = Change::over(None, "network".to_owned(), Action::Keep, [CREATE].into());
        let graph = Graph::new([network, producing, edit(consuming, record().basis())], state.iter())?;
        let executing = graph.execute(&run, async |step| match &step.change.work {
            Work::Calls(calls) if step.change.address == address() => site.follow(step, calls).await,
            Work::Calls(_) | Work::Replacement(_) => Ok(Outputs::new(ObjectReference::new::<Server>(Identity { id: disk.to_owned(), immutable: gigabytes.to_string() }, None))),
        });
        let unfinished = executing.await.unfinished.remove(&address());
        Ok::<_, Box<dyn Error>>(unfinished.map_or(Outcome::Completed, |unfinished| unfinished.try_as_failed().map_or(Outcome::Pending(Pending::Stopped), Outcome::from)))
    };
    site.servers.answer([answer]);
    release("disk-7", 1, |change, _| change).await?;
    let begun = record().last().map(|request| request.id);
    sleep(MINUTE).await;
    assert_eq!(release(disk, 2, edit).await?, expected);
    let ended = record();
    assert_eq!(ended.last().map(|request| request.id) != begun, (answer, &expected) == (Answer::Done, &Outcome::Completed), "only a finished request makes room for a new one");
    let inputs = ended.last().and_then(|request| request.inputs.get(&producer)).cloned();
    assert_eq!(inputs.as_deref(), Some(if expected == Outcome::Completed { disk } else { "disk-7" }));
    Ok(claim.release().await?)
}

#[rstest]
#[case::another_server(Server { size: 9, .. }, [Call::Resize(2)].into(), Outcome::Stale, 0)]
#[case::another_server_at_a_later_stage(Server { size: 9, .. }, [ENTER, Call::Resize(2)].into(), Outcome::Stale, 0)]
#[case::the_reviewed_server(Server { size: 1, .. }, [Call::Resize(2)].into(), Outcome::Completed, 3)]
#[case::the_reviewed_server_at_a_later_stage(Server { size: 1, .. }, [ENTER, Call::Resize(2)].into(), Outcome::Completed, 3)]
#[case::another_server_that_needs_no_order(Server { size: 9, running: false, .. }, [Call::Stop].into(), Outcome::Completed, 0)]
#[tokio::test(start_paused = true)]
async fn the_first_order_of_a_change_needs_the_reviewed_server(#[case] live: Server, #[case] work: Work, #[case] expected: Outcome, #[case] sent: usize) -> Result<(), StateFailure> {
    let site = Site::with(Guarantees { .. }, [[CREATE].into()]).await?;
    let before = site.servers.sent().len();
    site.servers.alter(|server| server.observed = live);
    let change = Change { observed: Some(Server { size: 1, .. }), ..site.change(work).await? };
    assert_eq!((site.perform(&change).await?, site.servers.sent().len() - before), (expected, sent));
    Ok(())
}

// --- [HISTORIES]

#[rstest]
#[case::a_creation(vec![apply([CREATE], Outcome::Completed), apply([CREATE], Outcome::Completed)], &[Hold::Managed], 1)]
#[case::a_creation_that_fails(vec![Event::Answer(Answer::Failed), apply([CREATE], rejected(NO_CAPACITY))], &[Hold::Left], 1)]
#[case::a_creation_beyond_the_limit(vec![Event::Limit(0), apply([CREATE], rejected(NO_CAPACITY))], &[Hold::Left], 1)]
#[case::a_refused_creation(vec![Event::Answer(Answer::Refused), apply([CREATE], NO_ROOM)], &[], 1)]
#[case::a_creation_nobody_shows(vec![Event::Answer(Answer::Ignored), apply([CREATE], Outcome::Unresolved)], &[], 1)]
#[case::a_creation_nobody_remembers(vec![Event::Answer(Answer::Expired), apply([CREATE], Outcome::Unresolved)], &[], 1)]
#[case::a_creation_that_waits_for_a_person(vec![Event::Answer(Answer::Awaiting(HOUR)), apply([CREATE], awaiting(SIGNATURE))], &[], 1)]
#[case::a_creation_that_vanishes(vec![Event::Answer(Answer::Vanishing(MINUTE)), apply([CREATE], rejected("the supplier no longer reports the object"))], &[], 1)]
#[case::a_created_server_that_is_let_go(vec![apply([CREATE], Outcome::Completed), apply([existing("object-1")], Outcome::Completed)], &[Hold::Unmarked], 2)]
#[case::a_failed_server_that_is_adopted(
    vec![Event::Answer(Answer::Failed), apply([CREATE], rejected(NO_CAPACITY)), apply([adopt("object-1")], Outcome::Completed)], &[Hold::Managed], 2)]
#[case::a_failed_server_that_is_let_go(
    vec![Event::Answer(Answer::Failed), apply([CREATE], rejected(NO_CAPACITY)), apply([existing("object-1")], Outcome::Completed)], &[Hold::Unmarked], 2)]
#[case::a_failed_server_that_no_declaration_names(
    vec![Event::Answer(Answer::Failed), apply([CREATE], rejected(NO_CAPACITY)), Event::Insert(None), apply([CREATE], abandoned(Some(NO_CAPACITY))),
        apply([existing("object-2")], abandoned(Some(NO_CAPACITY))), apply([adopt("object-2")], abandoned(Some(NO_CAPACITY)))], &[Hold::Left, Hold::Nothing], 1)]
#[case::a_failed_server_that_another_owner_took(
    vec![Event::Answer(Answer::Failed), apply([CREATE], rejected(NO_CAPACITY)), Event::Alter(|server| server.owner = Some(Owner::Request(Uuid::from_u128(7)))),
        apply([CREATE], Outcome::Completed)], &[Hold::Nothing, Hold::Managed], 2)]
#[case::a_server_whose_change_is_refused(vec![Event::Limit(1), apply([CREATE, Call::Resize(2)], NO_ROOM)], &[Hold::Left], 4)]
#[case::a_server_whose_change_is_refused_twice(
    vec![Event::Limit(1), apply([CREATE, Call::Resize(2)], NO_ROOM), apply([CREATE, Call::Resize(2)], NO_ROOM), apply([CREATE], Outcome::Completed), apply([CREATE], Outcome::Completed)],
    &[Hold::Managed], 7)]
#[case::a_refused_server_beside_one_that_left(
    vec![Event::Limit(1), apply([CREATE], Outcome::Completed), apply([Call::Create(1), Call::Resize(2)], NO_ROOM), apply([Call::Remove], Outcome::Completed),
        apply([CREATE], Outcome::Completed), apply([CREATE], Outcome::Completed)], &[Hold::Managed], 6)]
#[case::a_free_server_that_is_adopted(vec![Event::Insert(None), apply([adopt("object-1")], Outcome::Completed)], &[Hold::Managed], 1)]
#[case::a_free_server_that_is_read(vec![Event::Insert(None), apply([existing("object-1")], Outcome::Completed)], &[Hold::Unmarked], 0)]
#[case::a_server_of_somebody_else(
    vec![Event::Insert(Some(Owner::Request(Uuid::from_u128(7)))), apply([adopt("object-1")], Outcome::Refused(Some(Refusal::Foreign)))], &[Hold::Nothing], 0)]
#[case::a_creation_as_there_was_nothing_to_adopt(vec![apply([Call::AdoptOrCreate("object-9".to_owned())], Outcome::Completed)], &[Hold::Managed], 1)]
#[case::a_server_nobody_finds(vec![apply([existing("object-1")], Outcome::Refused(Some(Refusal::Absent)))], &[], 0)]
#[case::an_adopted_server_whose_change_is_refused(
    vec![Event::Limit(1), Event::Insert(None), apply([adopt("object-1"), Call::Resize(2)], NO_ROOM), apply([CREATE], abandoned(None)), apply([adopt("object-1")], Outcome::Completed)],
    &[Hold::Managed], 5)]
#[case::an_adopted_server_that_is_cleared_away(
    vec![Event::Limit(1), Event::Insert(None), apply([adopt("object-1"), Call::Resize(2)], NO_ROOM), apply([Call::Clear], Outcome::Completed)], &[Hold::Nothing], 5)]
#[case::an_adopted_server_that_is_cleared_away_beside_a_current_one(
    vec![apply([CREATE], Outcome::Completed), Event::Limit(1), Event::Insert(None), apply([adopt("object-2"), Call::Resize(2)], NO_ROOM), apply([Call::Clear], Outcome::Completed)],
    &[Hold::Managed, Hold::Nothing], 6)]
#[case::a_current_server_that_was_replaced(
    vec![apply([CREATE], Outcome::Completed), Event::Alter(|server| server.identity.immutable.push('2')), apply([Call::Resize(2)], Outcome::Refused(Some(Refusal::Replaced)))],
    &[Hold::Nothing], 1)]
#[case::a_current_server_with_another_owner(
    vec![apply([CREATE], Outcome::Completed), Event::Alter(|server| server.owner = Some(Owner::Request(Uuid::from_u128(7)))),
        apply([Call::Resize(2)], Outcome::Refused(Some(Refusal::Foreign)))], &[Hold::Unmarked], 1)]
#[case::an_unmarked_server_that_is_adopted_in_vain(
    vec![Event::Limit(1), apply([CREATE], Outcome::Completed), apply([Call::AdoptOrCreate("object-1".to_owned()), Call::Resize(2)], NO_ROOM), apply([adopt("object-1")], Outcome::Completed),
        apply([CREATE], Outcome::Completed)], &[Hold::Managed], 4, Guarantees { ownership: Ownership::Unrecorded, .. })]
#[case::a_server_replaced_while_it_changed(
    vec![apply([CREATE], Outcome::Completed), cut([Call::Resize(2)], Fault::CrashAfter, 1), Event::Alter(|server| server.identity.immutable.push('2')),
        apply([Call::Resize(2)], Outcome::Refused(Some(Refusal::Replaced)))], &[Hold::Nothing], 2)]
#[case::an_operator_who_looks_before_the_order(vec![settle([CREATE], Finding::Unknown, Outcome::Pending(Pending::Stopped))], &[], 0)]
#[case::an_operator_who_looks_after_a_cut(vec![cut([CREATE], Fault::CrashAfter, 1), settle([CREATE], Finding::Unknown, Outcome::Completed)], &[Hold::Managed], 1)]
#[case::an_operator_who_looks_too_early(
    vec![Event::Answer(Answer::After(HOUR)), cut([CREATE], Fault::CrashAfter, 1), settle([CREATE], Finding::Unknown, Outcome::Underway)], &[Hold::Ordered], 1)]
#[case::an_operator_who_looks_for_a_lost_order(
    vec![cut([CREATE], Fault::CrashBefore, 1), settle([CREATE], Finding::Unknown, Outcome::Pending(Pending::Unobserved))], &[], 1, Guarantees { idempotency: Idempotency::Name, .. })]
#[case::an_operator_who_looks_between_two_orders(
    vec![cut([ENTER, CREATE, Call::Resize(2)], Fault::CrashAfter, 1), settle([ENTER, CREATE, Call::Resize(2)], Finding::Unknown, Outcome::Pending(Pending::Unobserved)),
        apply([ENTER, CREATE, Call::Resize(2)], Outcome::Completed)], &[Hold::Managed], 4)]
#[case::an_operator_who_finds_nothing(
    vec![cut([CREATE], Fault::CrashBefore, 1), settle([CREATE], nothing("no server"), Outcome::Underway), apply([CREATE], Outcome::Unresolved),
        settle([CREATE], nothing("no server"), rejected("no server")), apply([CREATE], Outcome::Completed)], &[Hold::Managed], 2)]
#[case::an_operator_who_finds_a_server_without_a_mark(
    vec![cut([CREATE], Fault::CrashAfter, 0), apply([CREATE], Outcome::Unresolved), settle([CREATE], Finding::Unknown, Outcome::Unresolved),
        settle([CREATE], Finding::Object("object-1".to_owned()), Outcome::Completed)], &[Hold::Managed], 1, Guarantees { ownership: Ownership::Unrecorded, .. })]
#[case::an_operator_who_does_not_pay(
    vec![Event::Answer(Answer::Awaiting(HOUR)), apply([CREATE], awaiting(SIGNATURE)), settle([CREATE], nothing("nobody paid"), rejected("nobody paid"))], &[], 1)]
#[case::an_operator_whose_server_came_before_its_payment(
    vec![Event::Answer(Answer::Awaiting(HOUR)), apply([CREATE], awaiting(SIGNATURE)), Event::Wait(HOUR / 2), settle([CREATE], nothing("nobody paid"), awaiting(SIGNATURE)),
        Event::Wait(HOUR / 2), apply([CREATE], Outcome::Completed)], &[Hold::Managed], 1)]
#[case::an_operator_who_ends_a_lost_change(
    vec![cut([CREATE, Call::Stop], Fault::CrashBefore, 4), settle([CREATE, Call::Stop], nothing("nothing stopped it"), rejected("nothing stopped it"))], &[Hold::Left], 2)]
#[tokio::test(start_paused = true)]
async fn a_record_knows_what_became_of_each_server(
    #[case] events: Vec<Event>,
    #[case] holds: &[Hold],
    #[case] sent: usize,
    #[case(default(Guarantees { .. }))] guarantees: Guarantees,
) -> Result<(), StateFailure> {
    let (site, mut last) = (Site::new(guarantees), Outcome::Completed);
    for event in events {
        match event {
            Event::Answer(answer) => site.servers.answer([answer]),
            Event::Limit(size) => site.servers.limit(size),
            Event::Insert(owner) => drop(site.servers.insert(owner)),
            Event::Alter(change) => site.servers.alter(change),
            Event::Wait(time) => sleep(time).await,
            Event::Cut(work, fault, call) => {
                let (point, change) = (fault.at(call), site.change(work).await?);
                let ended = point.run(Site { servers: site.servers.behind(&point), ..site.clone() }.perform(&change)).await;
                assert!(ended.is_none(), "the program ended with {ended:?} before {point}");
            }
            Event::Apply(work, finding, outcome) => {
                let before = site.servers.sent().len();
                last = site.settle(&site.change(work.clone()).await?, finding.clone()).await?;
                assert_eq!(last, outcome, "{work:?}, {finding:?}");
                assert!(finding.is_none() || site.servers.sent().len() == before, "{finding:?} sent an order");
            }
        }
    }
    let record = site.record().await?;
    let known = site.servers.objects().iter().map(|found| hold(&record, found)).collect::<Vec<_>>();
    assert_eq!((known.as_slice(), site.servers.sent().len()), (holds, sent), "{record:?}");
    let requires_action = record.open().map(|open| open.waiting().as_ref().is_some_and(Waiting::requires_action));
    let is_open = matches!(last, Outcome::Unresolved | Outcome::Underway | Outcome::Pending(Pending::Awaiting(_) | Pending::Unobserved));
    assert_eq!(requires_action, is_open.then_some(last == awaiting(SIGNATURE)), "{record:?}");
    Ok(())
}

// --- [TIME]

#[rstest]
#[case::a_refused_stop_is_forced_at_once(|servers: &Servers| servers.answer([Answer::Refused]), Call::Resize(2), &[0..1, 0..1, 0..1, 0..1])]
#[case::a_stop_without_effect_is_repeated_and_forced_after_half_the_time(|servers: &Servers| servers.alter(|server| server.observed.has_agent = false), Call::Resize(2),
    &[0..1, 300..331, 480..482, 480..482, 480..482])]
#[case::a_creation_nobody_remembers_is_repeated_ever_later(|servers: &Servers| servers.answer([Answer::Expired; 3]), Call::Create(2), &[0..1, 1..3, 3..7, 7..15])]
#[tokio::test(start_paused = true)]
async fn an_order_without_effect_goes_out_again(#[case] prepared: fn(&Servers), #[case] call: Call, #[case] expected: &[Range<u64>]) -> Result<(), StateFailure> {
    let site = Site::with(Guarantees { idempotency: Idempotency::Name, .. }, [[CREATE].into()]).await?;
    prepared(&site.servers);
    let (before, began) = (site.servers.sent().len(), Instant::now());
    assert_eq!(site.apply([call]).await?, Outcome::Completed);
    let sent = site.servers.sent().into_iter().skip(before).map(|at| at.duration_since(began).as_secs()).collect::<Vec<_>>();
    assert!(sent.len() == expected.len() && iter::zip(expected, &sent).all(|(range, at)| range.contains(at)), "orders after {sent:?} s");
    Ok(())
}

// --- [SECRETS]

#[tokio::test(start_paused = true)]
async fn a_secret_kept_before_an_order_outlives_a_cut() -> Result<(), StateFailure> {
    let (site, issued) = (Site::new(Guarantees { .. }), Cell::new(0_u32));
    let change = site.change([CREATE]).await?;
    let ordering = async |servers: &Servers| {
        let program = site.run(&change, async |step| {
            let key = match step.request.secrets().cloned().flatten() {
                Some(key) => key,
                None => {
                    issued.update(|count| count + 1);
                    let key = secret(&format!("key {}", issued.get()));
                    step.keep_secrets(key.clone()).await?;
                    key
                }
            };
            let (server, _) = step.create(servers, 1).await?;
            Ok(Outputs::new(server).with_secrets(key))
        });
        program.await
    };
    let point = Fault::CrashAfter.at(1);
    assert!(point.run(ordering(&site.servers.behind(&point))).await.is_none());
    assert_eq!((ordering(&site.servers).await?, issued.get(), site.servers.objects().len()), (Outcome::Completed, 1, 1));
    assert_eq!(site.record().await?.outputs().and_then(|outputs| outputs.secrets.clone()), Some(secret("key 1")));
    Ok(())
}

#[rstest]
#[case::to_a_changed_declaration([Call::Create(2)].into(), None, Outcome::Completed)]
#[case::to_the_word_of_an_operator_alone([CREATE].into(), Some(nothing("nobody ordered it")), rejected("nobody ordered it"))]
#[tokio::test(start_paused = true)]
async fn a_request_that_only_kept_a_secret_gives_way(#[case] work: Work, #[case] finding: Option<Finding>, #[case] expected: Outcome) -> Result<(), StateFailure> {
    let site = Site::new(Guarantees { .. });
    let keeping = site.change([CREATE]).await?;
    let kept = site.run(&keeping, async |step| {
        step.keep_secrets(secret("key")).await?;
        Err(Failure::Effect(lost()))
    });
    assert_eq!(kept.await?, Outcome::Refused(lost().refusal()));
    assert!(site.record().await?.open().is_some_and(|open| open.secrets().is_some_and(Option::is_some)));
    let point = finding.as_ref().map_or_else(Failpoint::off, |_| Fault::Unreachable.at(0));
    let reached = Site { servers: site.servers.behind(&point), ..site.clone() };
    assert_eq!((reached.settle(&site.change(work).await?, finding).await?, site.record().await?.is_vacant()), (expected.clone(), expected != Outcome::Completed));
    Ok(())
}
