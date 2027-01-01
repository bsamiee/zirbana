use core::cell::{Cell, RefCell};
use core::error::Error;
use core::fmt;
use core::future::{pending, ready};
use core::num::NonZero;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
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
use uuid::Uuid;
use zirbana_accounts::{Identity, ObjectReference};
use zirbana_faults::block_on_paused;
use zirbana_provisioning::errors::{ChangeError, Failure, Fault, Pending, StepError};
use zirbana_provisioning::execution::{Event, Execution, Ledger, Run, Unfinished};
use zirbana_provisioning::graph::{Action, Change, Conflict, Graph, Reason, Wait};
use zirbana_provisioning::outputs::{Outputs, Reading, Secret};
use zirbana_provisioning::record::{Record, Request};
use zirbana_provisioning::resources::Resources;
use zirbana_state::{Scope, StateFailure};
use zirbana_state_tests::{Memory, holder, over};

use crate::servers::Server;
use crate::site::{self, CREATE, Machines};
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

impl<Address: Clone + Ord, E> From<Result<(), &Unfinished<Address, E>>> for Ending<Address> {
    fn from(ended: Result<(), &Unfinished<Address, E>>) -> Self {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Moment {
    Start,
    Wait,
    Effect,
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

fn endings<R: Resources, E>(execution: &Execution<R, E>) -> BTreeMap<R::Address, Ending<R::Address>> {
    let completed = execution.completed.keys().map(|address| (address.clone(), Ending::Completed));
    completed.chain(execution.unfinished.iter().map(|(address, unfinished)| (address.clone(), Ending::from(Err::<(), _>(unfinished))))).collect()
}

fn played(plan: &[Change<TestResources<usize, Work>>], limits: BTreeMap<Option<String>, NonZero<usize>>, [stop, drain]: [Option<u32>; 2]) -> Result<BTreeMap<usize, Course>, TestCaseError> {
    let (graph, courses) = (Graph::new(plan.iter().rev().cloned(), [])?, Mutex::new(BTreeMap::<usize, Course>::new()));
    let execution = block_on_paused(async {
        let began = Instant::now();
        let record = |address: &usize, event: Event<'_, usize, Failure<usize, fmt::Error>>| {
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
            let Work { seconds, is_failing, is_idle } = step.change.work;
            let work = sleep(Duration::from_secs(seconds));
            if is_idle {
                step.idle(work).await?
            } else {
                work.await
            }
            (!is_failing).then(Outputs::default).ok_or(Failure::Effect(fmt::Error))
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

// --- [FIXTURES] ------------------------------------------------------------------------

fn unfinished(pending: Pending) -> ChangeError<String> { ChangeError { address: site::address(), request: None, fault: Fault::Unfinished(pending) } }

fn needing<R: Resources<Address = String>>(address: &str, needs: &str, work: R::Work) -> Change<R> {
    Change { dependencies: [(needs.to_owned(), BTreeSet::new())].into(), ..change(address.to_owned(), Action::Create, work) }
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
#[case::completed(|| Ok(()), &["search", "server"], [("search", Ending::Completed), ("index", Ending::Completed), ("server", Ending::Completed)])]
#[case::failed(|| Err(fmt::Error), &["server"],
    [("search", Ending::Withheld(["server".to_owned()].into())), ("index", Ending::Withheld(["search".to_owned()].into())), ("server", Ending::Failed)])]
#[tokio::test(start_paused = true)]
async fn only_the_parts_that_a_whole_left_open_run_after_it(
    #[case] whole: fn() -> Result<(), fmt::Error>,
    #[case] attempts: &[&str],
    #[case] others: [(&str, Ending<String>); 3],
) -> Result<(), Box<dyn Error>> {
    let part = |name: &str, whole: &str| Change { part_of: Some(whole.to_owned()), ..change(name.to_owned(), Action::Create, ()) };
    let receipts = Change { part_of: Some("server".to_owned()), ..needing("receipts", "orders", ()) };
    let changes = [part("ledger", "server"), part("orders", "server"), receipts, part("search", "server"), part("index", "search"), change("server".to_owned(), Action::Create, ())];
    let started = RefCell::new(BTreeSet::new());
    let run = run::<_, Failure<String, fmt::Error>>(None);
    let execution = Graph::<TestResources<String, ()>>::new(changes, [])?.execute(&run, async |step| {
        started.borrow_mut().insert(step.change.address.clone());
        let settle = |part: &str, result: Result<(), fmt::Error>| step.settle_part(&part.to_owned(), result.map(|()| Outputs::default()).map_err(Failure::Effect));
        match step.change.address.as_str() {
            "server" => {
                settle("ledger", Ok(()));
                settle("orders", Err(fmt::Error));
                settle("receipts", Ok(()));
                settle("index", Err(fmt::Error));
                whole().map_err(Failure::Effect)?;
            }
            _ => settle("index", Ok(())),
        }
        Ok(Outputs::default())
    });
    let settled = [("ledger", Ending::Completed), ("orders", Ending::Failed), ("receipts", Ending::Withheld(["orders".to_owned()].into()))];
    let ended = settled.into_iter().chain(others).map(|(name, ending)| (name.to_owned(), ending)).collect();
    assert_eq!((endings(&execution.await), started.into_inner()), (ended, attempts.iter().map(|&name| name.to_owned()).collect()));
    Ok(())
}

// --- [INTERRUPTIONS]

#[rstest]
#[case::without_a_receipt(None, &["admit", "bounded", "idle", "pause", "remaining", "submit"])]
#[case::with_a_receipt(Some("sent"), &["admit", "idle", "pause"])]
#[tokio::test(start_paused = true)]
async fn a_draining_run_leaves_a_step_only_what_its_receipt_names(#[case] receipt: Option<&str>, #[case] stopped: &[&str]) -> Result<(), Failure<String, fmt::Error>> {
    let (drain, has_waited) = (CancellationToken::new(), AtomicBool::new(false));
    let watch = |_: &String, event: Event<'_, String, Failure<String, fmt::Error>>| _ = has_waited.fetch_or(matches!(event, Event::Waiting { .. }), Ordering::Relaxed);
    let run = Run { drain: Some(drain.clone()), events: Some(&watch), ..run(None) };
    let publishing = change::<TestResources<String, (), String>>("publish".to_owned(), Action::Run, ()).perform(&run, async |step| {
        if let Some(receipt) = receipt {
            step.submit(receipt).await?;
        }
        drain.cancel();
        let answers = [
            ("admit", step.admit().await.map(drop)),
            ("remaining", step.remaining().map(drop)),
            ("bounded", step.bounded(ready(())).await),
            ("submit", step.submit("answered").await),
            ("pause", step.pause(HALF, "it starts").await),
            ("idle", step.idle(ready(())).await),
        ];
        let refused = answers.into_iter().filter_map(|(operation, answer)| Some((operation, Failure::<_, fmt::Error>::from(answer.err()?).pending().cloned()))).collect::<BTreeMap<_, _>>();
        assert_eq!(refused, stopped.iter().map(|operation| (*operation, Some(Pending::Stopped))).collect());
        Ok(Outputs::default())
    });
    publishing.await?;
    assert!(!has_waited.into_inner(), "a step that may not wait told of a wait");
    Ok(())
}

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_takeover_prevents_unrecorded_effects_too(#[values(Moment::Start, Moment::Wait, Moment::Effect)] moment: Moment) -> Result<(), StateFailure> {
    let (environment, ann, dispatched) = (over(Memory::default()), holder("ann"), Cell::new(false));
    let claim = environment.claim::<String, Record<TestResources<String, ()>>>(Scope::everything(), &ann).await?;
    let taking_over = async |at: Moment| if at == moment { environment.take_over(&Scope::everything()).await.map(drop) } else { Ok(()) };
    taking_over(Moment::Start).await?;
    let installing = Change { recorded: false, ..change("install".to_owned(), Action::Run, ()) };
    let run = run::<_, Failure<String, StateFailure>>(Some(&claim));
    let refused = installing.perform(&run, async |step| {
        step.idle(Box::pin(taking_over(Moment::Wait))).await?.map_err(Failure::Effect)?;
        taking_over(Moment::Effect).await.map_err(Failure::Effect)?;
        step.perform(async { dispatched.set(true) }).await?;
        Ok(Outputs::default())
    });
    let refused = refused.await.err();
    let is_ended = |fault: &Fault| matches!(fault, Fault::Unrecorded(source) if matches!(source.get_ref().and_then(|cause| cause.downcast_ref()), Some(StateFailure::Ended { .. })));
    assert!(matches!(&refused, Some(Failure::Change(error)) if is_ended(&error.fault)) && !dispatched.get(), "{refused:?}");
    Ok(())
}

#[rstest]
#[case::while_it_asks_for_the_claim(|| -> BoxFuture<'static, io::Result<()>> { Box::pin(pending()) })]
#[case::while_it_writes(|| -> BoxFuture<'static, io::Result<()>> { Box::pin(ready(Ok(()))) })]
#[tokio::test(start_paused = true)]
async fn a_replaced_request_is_dropped_within_the_time_of_the_change(#[case] admits: fn() -> BoxFuture<'static, io::Result<()>>) {
    let records = Silent { record: Record { latest: Some(Request::new(Action::Update, vec![CREATE])), .. }, admits };
    let (run, began) = (run(Some(&records)), Instant::now());
    let keeping = Change { conflict: Conflict::Supersede, within: Some(HALF), ..change(site::address(), Action::Keep, site::Work::from([])) };
    let kept = keeping.perform(&run, async |step| Err(Failure::<_, fmt::Error>::Change(step.refused(Fault::Stale)))).await;
    assert_eq!((kept.as_ref().err().and_then(|failure| failure.pending()), began.elapsed()), (Some(&Pending::Expired), HALF), "{kept:?}");
}

#[rstest]
#[case::of_the_failure([Pending::Awaiting("an approval".to_owned()), Pending::Stopped], Some("an approval"))]
#[case::of_its_undo([Pending::Stopped, Pending::Awaiting("an approval".to_owned())], Some("an approval"))]
#[case::nothing([Pending::Expired, Pending::Stopped], None)]
fn a_failure_waits_while_any_part_of_it_does(#[case] parts: [Pending; 2], #[case] awaited: Option<&str>) {
    let [failure, undo] = parts.map(|pending| Failure::<_, fmt::Error>::from(unfinished(pending)));
    assert_eq!(failure.with_cleanup(undo).awaited(), awaited);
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
    let record = |address: &String, event: Event<'_, String, Failure<String, fmt::Error>>| log.lock().push(format!("{address} {event:?}"));
    let run = Run { events: Some(&record), ..run(Some(&claim)) };
    let execution = graph.execute(&run, async |step| {
        step.keep_secrets(secret()).await?;
        if step.change.inputs.contains(&password) {
            read.replace(step.earlier(&password).value().and_then(|outputs| outputs.secrets.clone()));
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
    let made = record.intend(&producer, Request::new(Action::Create, vec![CREATE]))?;
    record.complete(disk());
    let records = recorded.iter().map(|_| (&producer, &record));
    let producing = Change { basis: (recorded == Some(Action::Keep)).then_some(made), ..change(producer.clone(), recorded.unwrap_or(Action::Create), site::Work::from([CREATE])) };
    let consuming = Change { inputs: [producer.clone()].into(), ..change(consumer.clone(), Action::Create, site::Work::from([])) };
    let graph = Graph::new([producing, consuming], records)?;
    let (environment, ann, read) = (over(Memory::default()), holder("ann"), RefCell::new(None));
    let claim = environment.claim::<String, Record<Machines>>(Scope::everything(), &ann).await?;
    claim.set(producer.clone(), recorded.map(|_| record.clone())).await?;
    let run = run::<_, Failure<String, fmt::Error>>(Some(&claim));
    let execution = graph.execute(&run, async |step| {
        if step.change.address == producer {
            return recorded.map_or_else(|| Ok(disk()), |_| Err(Failure::Effect(fmt::Error)));
        }
        let unsupplied = matches!(step.input(&elsewhere), Err(ChangeError { fault: Fault::Unsupplied { producer }, .. }) if producer == elsewhere);
        read.replace(Some((step.input(&producer)?.clone(), unsupplied)));
        Ok(Outputs::default())
    });
    let result = execution.await;
    assert_eq!((read.into_inner(), result.completed.len()), (Some(("disk-7".to_owned(), true)), 2), "{result:?}");
    Ok(())
}

#[rstest]
#[case::completed("completed", Reading::Value("https://shop".to_owned()))]
#[case::failed("failed", Reading::Failed(BTreeMap::from([("failed".to_owned(), fmt::Error.to_string())])))]
#[case::pending("pending", Reading::Pending(BTreeMap::from([("pending".to_owned(), Wait::End)])))]
#[case::withheld("withheld", Reading::Pending(BTreeMap::from([("failed".to_owned(), Wait::Success), ("withheld".to_owned(), Wait::End)])))]
#[case::not_awaited("elsewhere", Reading::Unknown)]
#[tokio::test]
async fn a_step_tells_why_an_earlier_value_is_missing(#[case] name: String, #[case] expected: Reading<String, String>) -> Result<(), Box<dyn Error>> {
    let producers = ["completed", "failed", "pending"].map(str::to_owned);
    let reader = Change { after: producers.iter().cloned().chain(["withheld".to_owned()]).collect(), ..change("reader".to_owned(), Action::Create, ()) };
    let others = producers.into_iter().chain(["elsewhere".to_owned()]).map(|address| change(address, Action::Create, ()));
    let graph = Graph::<TestResources<String, (), (), String>>::new(others.chain([needing("withheld", "failed", ()), reader]), [])?;
    let (run, read) = (run::<_, Failure<String, fmt::Error>>(None), RefCell::new(None));
    let execution = graph.execute(&run, async |step| match step.change.address.as_str() {
        "completed" | "elsewhere" => Ok(Outputs::new("https://shop")),
        "pending" => Err(Failure::Change(unfinished(Pending::Awaiting("an approval".to_owned())))),
        "reader" => {
            read.replace(Some(step.earlier(&name).map(|outputs| outputs.values.clone())));
            Ok(Outputs::default())
        }
        _ => Err(Failure::Effect(fmt::Error)),
    });
    let result = execution.await;
    assert_eq!(read.into_inner(), Some(expected), "{result:?}");
    Ok(())
}

// --- [RECORDS]

#[tokio::test]
async fn a_prerequisite_can_intend_a_downstream_run_during_the_release() -> Result<(), Box<dyn Error>> {
    let (database, seed) = ("database".to_owned(), "seed".to_owned());
    let (environment, ann, intended) = (over(Memory::default()), holder("ann"), Cell::new(None));
    let claim = environment.claim::<String, Record<TestResources<String, (), Uuid>>>(Scope::everything(), &ann).await?;
    let release = Some(claim.id());
    let seeding = Change { action: Action::Run, reason: Reason::Required(database.clone()), ..needing(&seed, &database, ()) };
    let run = Run { release, ..run::<_, Failure<String, StateFailure>>(Some(&claim)) };
    let execution = Graph::new([change(database.clone(), Action::Create, ()), seeding], [])?.execute(&run, async |step| {
        if step.change.address == database {
            let mut record = Record::default();
            let request = Request { release, receipt: Some(step.request.id), ..Request::new(Action::Run, ()) };
            intended.set(Some((record.intend(&seed, request)?, Some(step.request.id))));
            claim.set(seed.clone(), Some(record)).await.map_err(Failure::Effect)?;
        }
        Ok(Outputs::default())
    });
    let result = execution.await;
    let applied = claim.state().get(&seed).and_then(|record| record.current.clone());
    assert_eq!(applied.as_ref().map(|request| (request.id, request.receipt)), intended.get(), "{result:?}");
    assert_eq!(applied.map(|request| request.dependencies), Some([database].into()));
    Ok(())
}

#[test]
fn a_change_performed_alone_replaces_no_protected_object() -> Result<(), Box<dyn Error>> {
    let mut record = Record::<Machines>::default();
    let basis = record.intend(&site::address(), Request::new(Action::Create, vec![CREATE]))?;
    record.complete(Outputs::default());
    record.protect(true);
    let records = Silent { record, admits: || Box::pin(ready(Ok(()))) };
    let replacing = Change { basis: Some(basis), ..change(site::address(), Action::Replace, site::Work::from([CREATE])) };
    let refused = block_on_paused(replacing.perform(&run(Some(&records)), async |_| Ok::<_, Failure<String, fmt::Error>>(Outputs::default())))?;
    assert!(matches!(&refused, Err(Failure::Change(ChangeError { fault: Fault::Invalid(_), .. }))), "{refused:?}");
    Ok(())
}
