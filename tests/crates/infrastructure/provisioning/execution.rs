use core::cell::{Cell, RefCell};
use core::error::Error;
use core::future::{pending, ready};
use core::{assert_matches, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::sync::nonpoison::Mutex;

use futures::future::{BoxFuture, OptionFuture};
use proptest::array::uniform2;
use proptest::option::weighted;
use proptest::prelude::{TestCaseError, prop_assert, prop_assert_eq};
use proptest::property_test;
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;
use zirbana_accounts::{Guarantees, Identity, ObjectReference};
use zirbana_faults::block_on_paused;
use zirbana_provisioning::errors::{ChangeError, Failure, Fault, Pending, StepError};
use zirbana_provisioning::execution::{Event, Execution, Ledger, Run, Unfinished};
use zirbana_provisioning::graph::{Action, Change, Conflict, Graph, Invalid, Reason};
use zirbana_provisioning::outputs::{Outputs, Secret};
use zirbana_provisioning::record::{Record, Request};
use zirbana_provisioning::resources::Resources;
use zirbana_state::{Scope, StateFailure};
use zirbana_state_tests::{Memory, holder, over};

use crate::procedures::Stage;
use crate::servers::{Server, lost};
use crate::site::{self, CREATE, Machines, Outcome, Site};
use crate::{TestResources, Work, account, change, changes, run};

// --- [VALUES] --------------------------------------------------------------------------

const HALF: Duration = Duration::from_millis(500);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Ending<Address> {
    Completed,
    Failed,
    Withheld(BTreeSet<Address>),
}

impl<R: Resources> From<Result<(), &Unfinished<R>>> for Ending<R::Address> {
    fn from(ended: Result<(), &Unfinished<R>>) -> Self {
        match ended {
            Ok(()) => Self::Completed,
            Err(Unfinished::Failed(_)) => Self::Failed,
            Err(Unfinished::Withheld(needs)) => Self::Withheld(needs.keys().cloned().collect()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Course {
    started: Option<u128> = None,
    ended: u128 = 0,
    ending: Ending<usize> = Ending::Completed,
}

impl Course {
    fn expected(change: &Change<TestResources<usize, Work>>, courses: &BTreeMap<usize, Self>, started: u128, halt: u128) -> Self {
        let Work { seconds, is_failing, is_idle } = change.work;
        let missing = change.dependencies.keys().filter(|need| courses.get(*need).is_none_or(|course| course.ending != Ending::Completed)).copied().collect::<BTreeSet<_>>();
        let ended = started + u128::from(seconds) * 2;
        match change.action {
            _ if !missing.is_empty() => Self { ended: started, ending: Ending::Withheld(missing), .. },
            Action::Keep => Self { ended: started, .. },
            _ if started >= halt => Self { ended: started, ending: Ending::Withheld(BTreeSet::new()), .. },
            _ if is_idle && ended > halt => Self { started: Some(started), ended: halt, ending: Ending::Withheld(BTreeSet::new()) },
            _ => Self { started: Some(started), ended, ending: if is_failing { Ending::Failed } else { Ending::Completed } },
        }
    }
}

struct Silent {
    record: Record<Machines>,
    admits: fn() -> BoxFuture<'static, io::Result<()>>,
}

impl Ledger<Machines> for Silent {
    fn admit_change(&self) -> BoxFuture<'_, io::Result<()>> { (self.admits)() }
    fn read(&self, _: &String) -> Option<Record<Machines>> { Some(self.record.clone()) }
    fn write<'write>(&'write self, _: &'write String, _: Record<Machines>) -> BoxFuture<'write, io::Result<()>> { Box::pin(pending()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn endings<R: Resources>(execution: &Execution<R>) -> BTreeMap<R::Address, Ending<R::Address>> {
    let completed = execution.completed.keys().map(|address| (address.clone(), Ending::Completed));
    completed.chain(execution.unfinished.iter().map(|(address, unfinished)| (address.clone(), Ending::from(Err::<(), _>(unfinished))))).collect()
}

fn played(plan: &[Change<TestResources<usize, Work>>], limits: BTreeMap<Option<String>, NonZero<usize>>, [stop, drain]: [Option<u32>; 2]) -> Result<BTreeMap<usize, Course>, TestCaseError> {
    let (graph, courses) = (Graph::new(plan.iter().rev().cloned(), [])?, Mutex::new(BTreeMap::<usize, Course>::new()));
    let execution = block_on_paused(async {
        let began = Instant::now();
        let record = |address: &usize, event: Event<'_, TestResources<usize, Work>>| {
            let (now, mut courses) = (began.elapsed().as_millis() / HALF.as_millis(), courses.lock());
            let course = courses.entry(*address).or_insert(Course { .. });
            match event {
                Event::Started { .. } => course.started = Some(now),
                Event::Ended(ended) => (course.ended, course.ending) = (now, ended.into()),
                Event::Waiting { .. } | Event::Submitted { .. } => (),
            }
        };
        let (stopping, draining) = (CancellationToken::new(), CancellationToken::new());
        let run = Run { limit: NonZero::<usize>::MAX, limits, stop: stopping.clone(), drain: Some(draining.clone()), events: Some(&record), ..run(None) };
        let running = graph.execute(&run, async |step| {
            for address in 0..plan.len() {
                let is_awaited = step.change.dependencies.contains_key(&address) || step.change.after.contains(&address);
                let ended = courses.lock().get(&address).filter(|_| is_awaited).map(|course| course.ending.clone());
                let told = step.earlier(&address).map(|outcome| Ending::<usize>::from(outcome.as_ref().map(|_| ())));
                assert_eq!(told, ended, "what {} learns of {address}", step.change.address);
            }
            let Work { seconds, is_failing, is_idle } = step.change.work;
            let work = sleep(Duration::from_secs(seconds));
            if is_idle {
                step.idle(work).await?
            } else {
                work.await
            }
            (!is_failing).then(Outputs::default).ok_or_else(|| Failure::Effect(ErrorKind::NotFound.into()))
        });
        let cancel = async |after: u32, token: &CancellationToken| {
            sleep(HALF * after).await;
            token.cancel();
        };
        let [stopped, drained] = [(stop, &stopping), (drain, &draining)].map(|(after, token)| OptionFuture::from(after.map(|after| cancel(after, token))));
        tokio::join!(running, stopped, drained).0
    })?;
    let courses = courses.into_inner();
    let ended = courses.iter().map(|(address, course)| (*address, course.ending.clone())).collect::<BTreeMap<_, _>>();
    prop_assert_eq!(ended, endings(&execution));
    Ok(courses)
}

fn due(courses: &BTreeMap<usize, Course>, change: &Change<TestResources<usize, Work>>) -> u128 {
    change.dependencies.keys().chain(&change.after).filter_map(|earlier| courses.get(earlier)).map(|course| course.ended).max().unwrap_or_default()
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SCHEDULE]

#[property_test]
fn a_change_starts_once_its_prerequisites_have_ended(
    #[strategy = changes()] plan: Vec<Change<TestResources<usize, Work>>>,
    #[strategy = uniform2(weighted(0.3, (0_u32..8).prop_map(|seconds| seconds * 2 + 1)))] halts: [Option<u32>; 2],
) {
    let (courses, halt) = (played(&plan, BTreeMap::new(), halts)?, halts.into_iter().flatten().min().map_or(u128::MAX, u128::from));
    for change in &plan {
        let expected = Course::expected(change, &courses, due(&courses, change), halt);
        prop_assert_eq!(courses.get(&change.address), Some(&expected));
    }
}

#[property_test]
fn a_limit_delays_the_changes_of_its_account_alone(
    #[strategy = changes()] plan: Vec<Change<TestResources<usize, Work>>>,
    #[strategy = (1_usize..3).prop_filter_map("a limit admits one change", NonZero::new)] limit: NonZero<usize>,
) {
    let limited = Some(account(0).to_string());
    let courses = played(&plan, [(limited.clone(), limit)].into(), [None; 2])?;
    let peers = || plan.iter().filter(|change| change.scope == limited && !change.work.is_idle).filter_map(|change| Some((change.address, courses.get(&change.address)?)));
    for change in &plan {
        let (due, course) = (due(&courses, change), courses.get(&change.address));
        let began = course.and_then(|course| course.started).unwrap_or(due);
        let expected = Course::expected(change, &courses, began, u128::MAX);
        prop_assert_eq!(course.map(|course| &course.ending), Some(&expected.ending));
        let busy = peers().filter(|(_, peer)| peer.started.is_some_and(|started| (started..peer.ended).contains(&began))).count();
        let is_freed = change.scope == limited && peers().any(|(address, peer)| address != change.address && peer.started.is_some() && peer.ended == began);
        prop_assert!(busy <= limit.get() && (began == due || began > due && is_freed), "{} was due at {due} and began at {began} beside {busy}: {courses:?}", change.address);
    }
}

#[rstest]
#[case::completed(Ok(()), &["search", "server"], [("search", Ending::Completed), ("index", Ending::Completed), ("server", Ending::Completed)])]
#[case::failed(Err(ErrorKind::NotFound), &["server"],
    [("search", Ending::Withheld(["server".to_owned()].into())), ("index", Ending::Withheld(["search".to_owned()].into())), ("server", Ending::Failed)])]
#[tokio::test(start_paused = true)]
async fn only_the_parts_that_a_whole_left_open_run_after_it(
    #[case] whole: Result<(), ErrorKind>,
    #[case] attempts: &[&str],
    #[case] others: [(&str, Ending<String>); 3],
) -> Result<(), Invalid<String>> {
    let part = |name: &str, whole: &str| Change { part_of: Some(whole.to_owned()), ..change(name.to_owned(), Action::Create, ()) };
    let receipts = Change { dependencies: [("orders".to_owned(), BTreeSet::new())].into(), ..part("receipts", "server") };
    let changes = [part("ledger", "server"), part("orders", "server"), receipts, part("search", "server"), part("index", "search"), change("server".to_owned(), Action::Create, ())];
    let (started, run) = (RefCell::new(BTreeSet::new()), run(None));
    let answer = |result: Result<(), ErrorKind>| result.map(|()| Outputs::default()).map_err(|failed| Failure::Effect(failed.into()));
    let execution = Graph::<TestResources<String, ()>>::new(changes, [])?.execute(&run, async |step| {
        started.borrow_mut().insert(step.change.address.clone());
        let is_server = step.change.address == "server";
        let index = if is_server { Err(ErrorKind::NotFound) } else { Ok(()) };
        for (part, result) in [("ledger", Ok(())), ("orders", Err(ErrorKind::NotFound)), ("receipts", Ok(())), ("index", index)] {
            step.settle_part(&part.to_owned(), answer(result));
        }
        answer(if is_server { whole } else { Ok(()) })
    });
    let settled = [("ledger", Ending::Completed), ("orders", Ending::Failed), ("receipts", Ending::Withheld(["orders".to_owned()].into()))];
    let ended = settled.into_iter().chain(others).map(|(name, ending)| (name.to_owned(), ending)).collect();
    assert_eq!((endings(&execution.await), started.into_inner()), (ended, attempts.iter().map(|&name| name.to_owned()).collect()));
    Ok(())
}

// --- [INTERRUPTIONS]

#[rstest]
#[case::without_a_receipt(None, &["admit", "bounded", "idle", "pause", "remaining", "submit"])]
#[case::with_a_receipt(Some(Stage::Ordering { offer: 1 }), &["admit", "idle", "pause"])]
#[tokio::test(start_paused = true)]
async fn a_draining_run_leaves_a_step_only_what_its_receipt_names(#[case] receipt: Option<Stage>, #[case] stopped: &[&str]) -> Result<(), StateFailure> {
    let site = Site::new(Guarantees { .. });
    let change = site.change(site::Work::from([])).await?;
    let draining = site.run(&change, async |step| {
        if let Some(stage) = &receipt {
            step.submit(stage.clone()).await?;
        }
        site.drain.cancel();
        let answers = [
            ("admit", step.admit().await.map(drop)),
            ("remaining", step.remaining().map(drop)),
            ("bounded", step.bounded(ready(())).await),
            ("submit", step.submit(Stage::Ordering { offer: 2 }).await),
            ("pause", step.pause(HALF, "it starts").await),
            ("idle", step.idle(ready(())).await),
        ];
        let refused = answers.into_iter().filter_map(|(operation, answer)| Some((operation, Outcome::from(Failure::Change(answer.err()?))))).collect::<BTreeMap<_, _>>();
        assert_eq!(refused, stopped.iter().map(|&operation| (operation, Outcome::Pending(Pending::Stopped))).collect());
        Ok(Outputs::default())
    });
    assert_eq!(draining.await?, Outcome::Completed);
    Ok(())
}

#[rstest]
#[case::while_it_asks_for_the_claim(|| -> BoxFuture<'static, io::Result<()>> { Box::pin(pending()) })]
#[case::while_it_writes(|| -> BoxFuture<'static, io::Result<()>> { Box::pin(ready(Ok(()))) })]
#[tokio::test(start_paused = true)]
async fn a_replaced_request_is_dropped_within_the_time_of_the_change(#[case] admits: fn() -> BoxFuture<'static, io::Result<()>>) {
    let records = Silent { record: Record { latest: Some(Request::new(Action::Update, [CREATE])), .. }, admits };
    let (run, began) = (run(Some(&records)), Instant::now());
    let keeping = Change { conflict: Conflict::Supersede, within: Some(HALF), ..change(site::address(), Action::Keep, site::Work::from([])) };
    let kept = keeping.perform(&run, async |step| Err(step.refused(Fault::Stale).into())).await;
    assert_eq!((kept.map_or_else(Outcome::from, |_| Outcome::Completed), began.elapsed()), (Outcome::Expired { waited: false }, HALF));
}

#[rstest]
#[case::of_the_failure([Pending::Awaiting("an approval".to_owned()), Pending::Stopped], Some("an approval"))]
#[case::of_its_undo([Pending::Stopped, Pending::Awaiting("an approval".to_owned())], Some("an approval"))]
#[case::nothing([Pending::Expired(None), Pending::Stopped], None)]
fn a_failure_waits_while_any_part_of_it_does(#[case] parts: [Pending; 2], #[case] awaited: Option<&str>) {
    let [failure, undo] = parts.map(|pending| Failure::<_, io::Error>::from(ChangeError { address: site::address(), request: None, fault: Fault::Unfinished(pending) }));
    assert_eq!(failure.with_cleanup(undo).awaited(), awaited);
}

#[rstest]
#[case::before_its_step_begins(0)]
#[case::while_its_step_waits(1)]
#[case::before_its_effect(2)]
#[tokio::test(start_paused = true)]
async fn a_takeover_prevents_unrecorded_effects_too(#[case] moment: usize) -> Result<(), StateFailure> {
    let (environment, ann, reached, dispatched) = (over(Memory::default()), holder("ann"), Cell::new(0), Cell::new(false));
    let claim = environment.claim::<String, Record<TestResources<String, ()>>>(Scope::everything(), &ann).await?;
    let passing = async |at: usize| {
        reached.set(at);
        if at == moment { environment.take_over(&Scope::everything()).await.map(drop) } else { Ok(()) }
    };
    passing(0).await?;
    let (installing, run) = (Change { recorded: false, ..change("install".to_owned(), Action::Run, ()) }, run(Some(&claim)));
    let refused = installing.perform(&run, async |step| {
        let failed = |failure: StateFailure| Failure::Effect(io::Error::from(failure));
        step.idle(Box::pin(passing(1))).await?.map_err(failed)?;
        passing(2).await.map_err(failed)?;
        step.perform(async { dispatched.set(true) }).await?;
        Ok(Outputs::default())
    });
    assert_matches!(refused.await, Err(Failure::Change(ChangeError { fault: Fault::Unrecorded(_), .. })));
    assert_eq!((reached.get(), dispatched.get()), (moment, false), "whoever lost its claim went on beside the next holder");
    Ok(())
}

// --- [VALUES_OF_OTHERS]

#[tokio::test]
async fn consumers_read_secrets_that_plans_events_results_and_reports_hide() -> Result<(), Box<dyn Error>> {
    let (secret, password) = (|| Secret::from(SecretString::from("correct horse")), "password".to_owned());
    let consumer = Change { inputs: [password.clone()].into(), ..change("database".to_owned(), Action::Create, ()) };
    let graph = Graph::<TestResources<String, ()>>::new([consumer, change(password.clone(), Action::Create, ())], [])?;
    let (environment, ann) = (over(Memory::default()), holder("ann"));
    let claim = environment.claim::<String, Record<TestResources<String, ()>>>(Scope::everything(), &ann).await?;
    let (log, read) = (Mutex::new(vec![format!("{graph}{graph:?}")]), RefCell::new(None));
    let record = |address: &String, event: Event<'_, TestResources<String, ()>>| log.lock().push(format!("{address} {event:?}"));
    let run = Run { events: Some(&record), ..run(Some(&claim)) };
    let execution = graph.execute(&run, async |step| {
        step.keep_secrets(secret()).await?;
        if step.change.inputs.contains(&password) {
            read.replace(step.earlier(&password).and_then(|earlier| earlier.as_ref().ok()?.secrets.clone()));
        }
        record(&step.change.address, Event::Submitted { object: Some(&format!("{step:?}")) });
        Ok(Outputs::default().with_secrets(secret()))
    });
    let result = execution.await;
    let records = claim.state().iter().map(|(_, record)| record.clone()).collect::<Vec<_>>();
    let stored = serde_json::to_string(&records)?;
    let reported = serde_json::to_string(&records.into_iter().map(|record| record.map(Request::redacted)).collect::<Vec<_>>())?;
    let shown = format!("{:?}{result:?}{reported}", log.lock());
    let holds_secret = |text: &str| text.contains(secret().expose_secret());
    assert_eq!((read.into_inner(), holds_secret(&stored), holds_secret(&shown)), (Some(secret()), true, false), "{shown}");
    Ok(())
}

#[rstest]
#[case::made_in_this_run(None)]
#[case::made_in_an_earlier_run(Some(Action::Create))]
#[case::kept(Some(Action::Keep))]
#[tokio::test]
async fn consumers_get_what_new_and_recorded_producers_supply(#[case] recorded: Option<Action>) -> Result<(), Box<dyn Error>> {
    let [producer, consumer, elsewhere] = ["producer", "consumer", "elsewhere"].map(str::to_owned);
    let disk = || Outputs::<Machines>::new(ObjectReference::new::<Server>(Identity { id: "disk-7".to_owned(), immutable: "first".to_owned() }, None));
    let mut record = Record::default();
    let made = record.intend(&producer, Request::new(Action::Create, [CREATE]))?;
    record.complete(disk());
    let records = recorded.iter().map(|_| (&producer, &record));
    let producing = Change { basis: (recorded == Some(Action::Keep)).then_some(made), ..change(producer.clone(), recorded.unwrap_or(Action::Create), site::Work::from([CREATE])) };
    let consuming = Change { inputs: [producer.clone()].into(), ..change(consumer.clone(), Action::Create, site::Work::from([])) };
    let graph = Graph::new([producing, consuming, change(elsewhere.clone(), Action::Create, site::Work::from([]))], records)?;
    let (environment, ann, read) = (over(Memory::default()), holder("ann"), RefCell::new(None));
    let claim = environment.claim::<String, Record<Machines>>(Scope::everything(), &ann).await?;
    claim.set(producer.clone(), recorded.map(|_| record.clone())).await?;
    let run = run(Some(&claim));
    let execution = graph.execute(&run, async |step| {
        if step.change.address == consumer {
            let is_foreign = step.earlier(&elsewhere).is_none() && matches!(step.input(&elsewhere), Err(ChangeError { fault: Fault::Unsupplied { producer }, .. }) if producer == elsewhere);
            read.replace(Some((step.input(&producer)?.clone(), is_foreign)));
        } else if step.change.address == producer && recorded.is_some() {
            return Err(Failure::Effect(lost()));
        }
        Ok(disk())
    });
    let result = execution.await;
    assert_eq!((read.into_inner(), result.completed.len()), (Some(("disk-7".to_owned(), true)), 3), "{result:?}");
    Ok(())
}

#[tokio::test]
async fn a_prerequisite_can_intend_a_downstream_run_during_the_release() -> Result<(), Box<dyn Error>> {
    let (database, seed) = ("database".to_owned(), "seed".to_owned());
    let (environment, ann, intended) = (over(Memory::default()), holder("ann"), Cell::new(None));
    let claim = environment.claim::<String, Record<TestResources<String, ()>>>(Scope::everything(), &ann).await?;
    let release = Some(claim.id());
    let seeding = Change { reason: Reason::Required(database.clone()), dependencies: [(database.clone(), BTreeSet::new())].into(), ..change(seed.clone(), Action::Run, ()) };
    let run = Run { release, ..run(Some(&claim)) };
    let execution = Graph::new([change(database.clone(), Action::Create, ()), seeding], [])?.execute(&run, async |step| {
        if step.change.address == database {
            let mut record = Record::default();
            intended.set(Some(record.intend(&seed, Request { release, receipt: Some(()), ..Request::new(Action::Run, ()) })?));
            claim.set(seed.clone(), Some(record)).await.map_err(|failed| Failure::Effect(failed.into()))?;
        }
        Ok(Outputs::default())
    });
    let result = execution.await;
    let applied = claim.state().get(&seed).and_then(|record| record.current.clone());
    assert_eq!(applied.as_ref().map(|request| request.id), intended.get(), "{result:?}");
    assert_eq!(applied.map(|request| (request.receipt, request.dependencies)), Some((Some(()), [database].into())), "what it was intended with and what it needed");
    Ok(())
}
