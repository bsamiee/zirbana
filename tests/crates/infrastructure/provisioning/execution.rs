use core::cell::{Cell, RefCell};
use core::future::{pending, ready};
use core::sync::atomic::{AtomicBool, Ordering};
use core::{assert_matches, num::NonZero, ops::Range, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::nonpoison::Mutex;

use futures::FutureExt;
use futures::future::{BoxFuture, OptionFuture};
use jiff::Timestamp;
use proptest::option::weighted;
use proptest::prelude::{prop_assert, prop_assert_eq};
use proptest::{property_test, sample::select};
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use tokio::task::yield_now;
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_faults::block_on_paused;
use zirbana_provisioning::errors::{ChangeError, Fault, Pending, StepError};
use zirbana_provisioning::execution::{Event, Execution, Ledger, Run, Unfinished};
use zirbana_provisioning::graph::{Action, Change, Graph, Reason, Wait};
use zirbana_provisioning::outputs::{Outputs, Reading, Secret};
use zirbana_provisioning::record::{Record, Request};
use zirbana_provisioning::resources::Resources;
use zirbana_state::{Scope, StateFailure};
use zirbana_state_tests::{Memory, holder, over};

use crate::{TestError, TestResources, Work, account, change, changes, claim_state};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct Disks;

impl Resources for Disks {
    type Address = String;
    type Work = u32;
    type Receipt = Uuid;
    type Outputs = Option<Disk>;
    type Supplied = String;

    fn supplied(outputs: &Outputs<Self>) -> Option<String> { outputs.values.as_ref().map(|disk| disk.id.clone()) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Disk {
    id: String,
    size: u32,
}

// --- [LEDGERS]

struct Silent {
    record: Record<Disks>,
    admits: bool,
}

impl Ledger<Disks> for Silent {
    fn admit_change(&self) -> BoxFuture<'_, io::Result<()>> { if self.admits { Box::pin(ready(Ok(()))) } else { Box::pin(pending()) } }

    fn read(&self, _: &String) -> Option<Record<Disks>> { Some(self.record.clone()) }

    fn write<'write>(&'write self, _: &'write String, _: Record<Disks>) -> BoxFuture<'write, io::Result<()>> { Box::pin(pending()) }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn disk(size: u32) -> Disk { Disk { id: "disk-7".to_owned(), size } }

struct Attempt {
    elapsed: Range<Duration>,
    is_idle: bool,
    succeeded: bool,
}

fn withheld<R: Resources, E>(execution: &Execution<R, E>) -> BTreeMap<R::Address, BTreeMap<R::Address, Wait>> {
    let needs = |(address, unfinished): (&R::Address, &Unfinished<R::Address, E>)| if let Unfinished::Withheld(needs) = unfinished { Some((address.clone(), needs.clone())) } else { None };
    execution.unfinished.iter().filter_map(needs).collect()
}

fn failed<R: Resources, E>(execution: &Execution<R, E>) -> Vec<R::Address> {
    execution.unfinished.iter().filter(|(_, unfinished)| matches!(unfinished, Unfinished::Failed(_))).map(|(address, _)| address.clone()).collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn scheduling_respects_dependencies_scope_limits_cancellation_and_draining(
    #[strategy = changes()] plan: Vec<Change<TestResources<usize, Work>>>,
    #[strategy = select(vec![1, 2, 64])] limit: usize,
    #[strategy = weighted(0.5, (0_u64..8).prop_map(|seconds| Duration::from_secs(seconds) + Duration::from_millis(500)))] stopped: Option<Duration>,
    drains: bool,
) {
    let graph = Graph::new(plan.iter().rev().cloned(), [])?;
    let attempts = RefCell::new(BTreeMap::new());
    let execution = block_on_paused(async {
        let (began, stop) = (Instant::now(), CancellationToken::new());
        let halt = if drains { CancellationToken::new() } else { stop.clone() };
        let run = Run { limit: NonZero::new(limit).unwrap_or(NonZero::<usize>::MIN), stop: halt, drain: Some(stop.clone()), .. };
        let running = graph.execute(&run, async |step| {
            let (address, work) = (step.change.address, step.change.work);
            let (started, delay) = (began.elapsed(), sleep(Duration::from_secs(work.seconds)));
            let waited = if work.is_idle { step.idle(delay).await } else { delay.map(Ok).await };
            let succeeded = waited.is_ok() && !work.is_failing;
            attempts.borrow_mut().insert(address, Attempt { elapsed: started..began.elapsed(), is_idle: work.is_idle, succeeded });
            succeeded.then(Outputs::default).ok_or_else(|| ChangeError { address, request: None, fault: Fault::Rejected(String::new()) })
        });
        let cancel = async |after| {
            sleep(after).await;
            stop.cancel();
        };
        tokio::join!(running, OptionFuture::from(stopped.map(cancel))).0
    })?;
    let (attempts, withheld) = (attempts.into_inner(), withheld(&execution));
    let mut outcomes = BTreeMap::<usize, (bool, Duration)>::new();
    for change in &plan {
        let address = change.address;
        let missing = change.dependencies.keys().copied().filter(|need| outcomes.get(need).is_none_or(|(succeeded, _)| !succeeded)).collect::<BTreeSet<_>>();
        let ready = change.dependencies.keys().chain(&change.after).filter_map(|before| outcomes.get(before)).map(|(_, end)| *end).max().unwrap_or_default();
        let outcome = match attempts.get(&address) {
            Some(attempt) => {
                let started = attempt.elapsed.start;
                prop_assert!(missing.is_empty() && change.action != Action::Keep, "{} ran without {:?}", address, missing);
                prop_assert!(started == ready || (started > ready && limit < 64), "{} started at {:?}, ready at {:?}", address, started, ready);
                prop_assert!(stopped.is_none_or(|end| started <= end), "{} started at {:?} after cancellation", address, started);
                prop_assert!(!drains || attempt.is_idle || attempt.succeeded != change.work.is_failing, "{} ended before its work while draining", address);
                prop_assert!(!attempt.is_idle || stopped.is_none_or(|end| attempt.elapsed.end <= end), "{} still waited after the end of the run", address);
                (attempt.succeeded, attempt.elapsed.end)
            }
            None => {
                let kept = change.action == Action::Keep && missing.is_empty();
                let needs = withheld.get(&address).map(|needs| needs.keys().copied().collect::<BTreeSet<_>>());
                prop_assert_eq!(needs, (!kept).then(|| missing.clone()), "dependencies of {}", address);
                prop_assert!(kept || !missing.is_empty() || stopped.is_some(), "{} never started", address);
                (kept, ready)
            }
        };
        outcomes.insert(address, outcome);
    }
    let expected = |success| outcomes.iter().filter(|(address, (done, _))| *done == success && !withheld.contains_key(address)).map(|(address, _)| *address).collect::<Vec<_>>();
    prop_assert_eq!((failed(&execution), execution.completed.into_keys().collect::<Vec<_>>()), (expected(false), expected(true)));
    let concurrent =
        |(address, attempt): (&usize, &Attempt)| attempts.iter().filter(|(other, run)| account(**other) == account(*address) && !run.is_idle && run.elapsed.contains(&attempt.elapsed.start)).count();
    let peak = attempts.iter().map(concurrent).max();
    prop_assert!(peak <= Some(limit), "{:?} concurrent changes in one scope", peak);
}

#[tokio::test]
async fn cancellation_on_start_prevents_dispatch_without_a_ledger() -> Result<(), TestError> {
    let address = "install".to_owned();
    let graph = Graph::<TestResources<String, ()>>::new([change(address.clone(), Action::Run, ())], [])?;
    let stop = CancellationToken::new();
    let cancel = |_: &String, event: Event<'_, String, TestError>| {
        if matches!(event, Event::Started { .. }) {
            stop.cancel();
        }
    };
    let run = Run { limit: NonZero::<usize>::MIN, stop: stop.clone(), events: Some(&cancel), .. };
    let dispatched = Cell::new(false);
    let result = graph
        .execute(&run, async |_| {
            dispatched.set(true);
            Ok(Outputs::default())
        })
        .await;
    assert_eq!((dispatched.get(), withheld(&result)), (false, BTreeMap::from([(address, BTreeMap::new())])), "{result:?}");
    Ok(())
}

#[rstest]
#[case::without_a_receipt(false, &["admit", "bounded", "idle", "pause", "remaining", "submit"])]
#[case::with_a_receipt(true, &["admit", "idle", "pause"])]
#[tokio::test(start_paused = true)]
async fn a_draining_run_leaves_a_step_only_what_its_receipt_names(#[case] is_sent: bool, #[case] stopped: &[&str]) -> Result<(), TestError> {
    let address = "publish".to_owned();
    let graph = Graph::<TestResources<String, (), String>>::new([change(address.clone(), Action::Run, ())], [])?;
    let (drain, has_waited, answers) = (CancellationToken::new(), AtomicBool::new(false), RefCell::new(BTreeMap::new()));
    let watch = |_: &String, event: Event<'_, String, TestError>| _ = has_waited.fetch_or(matches!(event, Event::Waiting { .. }), Ordering::Relaxed);
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), drain: Some(drain.clone()), events: Some(&watch), .. };
    let execution = graph.execute(&run, async |step| {
        if is_sent {
            step.submit("sent").await?;
        }
        drain.cancel();
        let asked = [
            ("admit", step.admit().await.map(drop)),
            ("remaining", step.remaining().map(drop)),
            ("bounded", step.bounded(ready(())).await),
            ("submit", step.submit("answered").await),
            ("pause", step.pause(Duration::from_secs(1), "it starts").await),
            ("idle", step.idle(ready(())).await),
        ];
        answers.replace(asked.into_iter().filter_map(|(operation, answer)| Some((operation, answer.err()?.pending().cloned()))).collect());
        Ok(Outputs::default())
    });
    let result = execution.await;
    let expected = stopped.iter().map(|operation| (*operation, Some(Pending::Stopped))).collect::<BTreeMap<_, _>>();
    assert_eq!((answers.into_inner(), has_waited.into_inner(), result.completed.contains_key(&address)), (expected, false, true), "{result:?}");
    Ok(())
}

#[rstest]
#[case::before_dispatch(false)]
#[case::while_idle(true)]
#[tokio::test]
async fn takeover_prevents_dispatch_even_for_unrecorded_work(#[case] while_idle: bool) -> Result<(), TestError> {
    let environment = over(Memory::default());
    let claim = environment.claim::<_, Record<TestResources<String, ()>>>(Scope::everything(), &holder("ann")).await?;
    let (install, publish) = ("install".to_owned(), "publish".to_owned());
    let graph = Graph::new(
        [Change { recorded: false, ..change(install.clone(), Action::Run, ()) }, Change { dependencies: [(install.clone(), BTreeSet::new())].into(), ..change(publish.clone(), Action::Run, ()) }],
        [],
    )?;
    let dispatched = Cell::new(false);
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&claim), .. };
    if !while_idle {
        environment.take_over(&Scope::everything()).await?;
    }
    let installing = graph.execute(&run, async |step| {
        if while_idle {
            step.idle(Box::pin(environment.take_over(&Scope::everything()))).await??;
        }
        dispatched.set(true);
        Ok::<_, TestError>(Outputs::default())
    });
    let result = Box::pin(installing).await;
    assert_matches!(
        (dispatched.get(), result.unfinished.get(&install)),
        (false, Some(Unfinished::Failed(TestError::Change(ChangeError { fault: Fault::Unrecorded(source), .. })))) if matches!(source.get_ref().and_then(|cause| cause.downcast_ref()),
            Some(StateFailure::Ended { .. })),
        "{result:?}"
    );
    assert_eq!(withheld(&result), BTreeMap::from([(publish, BTreeMap::from([(install, Wait::Success)]))]));
    Ok(())
}

#[tokio::test]
async fn consumers_read_secrets_that_plans_events_results_and_reports_hide() -> Result<(), TestError> {
    let secret = || Secret::from(SecretString::from("correct horse"));
    let (database, password) = ("database".to_owned(), "password".to_owned());
    let consumer = Change { inputs: [password.clone()].into(), ..change(database, Action::Create, ()) };
    let graph = Graph::<TestResources<String, ()>>::new([consumer, change(password.clone(), Action::Create, ())], [])?;
    let claim = claim_state::<TestResources<String, ()>>().await?;
    let (log, read) = (Mutex::new(vec![format!("{graph}{graph:?}")]), RefCell::new(None));
    let record = |address: &String, event: Event<'_, String, TestError>| log.lock().push(format!("{address} {event:?}"));
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&claim), events: Some(&record), .. };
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
    Ok(claim.release().await?)
}

#[rstest]
#[case::made_in_this_run(None)]
#[case::made_in_an_earlier_run(Some(Action::Create))]
#[case::kept(Some(Action::Keep))]
#[tokio::test]
async fn consumers_get_what_new_and_recorded_producers_supply(#[case] recorded: Option<Action>) -> Result<(), TestError> {
    let [producer, consumer, elsewhere] = ["producer", "consumer", "elsewhere"].map(str::to_owned);
    let claim = claim_state::<Disks>().await?;
    let mut record = Record::default();
    let basis = match recorded {
        Some(action) => {
            let id = record.intend(&producer, Action::Create, 1, None, None)?;
            record.complete(Outputs::new(Some(disk(1))));
            claim.set(producer.clone(), Some(record)).await?;
            (action == Action::Keep).then_some(id)
        }
        None => None,
    };
    let producing = Change { basis, ..change(producer.clone(), recorded.unwrap_or(Action::Create), 1) };
    let consuming = Change { inputs: [producer.clone()].into(), ..change(consumer.clone(), Action::Create, 0) };
    let graph = Graph::new([producing, consuming], claim.state().iter())?;
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&claim), .. };
    let read = RefCell::new(None);
    let execution = graph.execute(&run, async |step| match recorded {
        _ if step.change.address == consumer => {
            let refused = step.input(&elsewhere).err().and_then(|refused| if let Fault::Unsupplied { producer } = refused.fault { Some(producer) } else { None });
            read.replace(Some((step.input(&producer)?.clone(), refused)));
            Ok(Outputs::default())
        }
        None => Ok(Outputs::new(Some(disk(1)))),
        Some(_) => Err(TestError::Fixture),
    });
    let result = execution.await;
    let expected = ("disk-7".to_owned(), Some(elsewhere));
    assert_eq!((read.into_inner(), result.completed.len()), (Some(expected), 2), "{result:?}");
    Ok(claim.release().await?)
}

#[rstest]
#[case::while_it_asks_for_the_claim(false)]
#[case::while_it_writes(true)]
#[tokio::test(start_paused = true)]
async fn a_replaced_request_is_dropped_within_the_time_of_the_change(#[case] admits: bool) {
    let (within, began) = (Duration::from_secs(5), Instant::now());
    let open = Request { id: Uuid::from_u128(9), at: Timestamp::now(), action: Action::Run, work: 2, basis: None, .. };
    let records = Silent { record: Record { latest: Some(open), .. }, admits };
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&records), .. };
    let keeping = Change { supersedes: true, within: Some(within), ..change("disk".to_owned(), Action::Keep, 1) };
    let kept = keeping.perform(&run, async |_| Err(TestError::Fixture)).await;
    assert!(matches!(&kept, Err(failure) if failure.pending() == Some(&Pending::Expired)), "{kept:?}");
    assert_eq!(began.elapsed(), within);
}

#[rstest]
#[case::the_same_disk_grew("disk-7", |change| change, true)]
#[case::another_disk("disk-8", |change| change, false)]
#[case::another_disk_for_work_that_may_be_replaced("disk-8", |change| Change { supersedes: true, ..change }, true)]
#[case::another_dependency("disk-7", |change| Change { dependencies: [("network".to_owned(), BTreeSet::new())].into(), ..change }, false)]
#[case::another_dependency_of_work_that_may_be_replaced("disk-7", |change| Change { supersedes: true, dependencies: [("network".to_owned(), BTreeSet::new())].into(), ..change }, true)]
#[tokio::test]
async fn an_open_request_goes_on_where_it_stood_while_what_it_needs_allows_it(#[case] id: &str, #[case] edit: fn(Change<Disks>) -> Change<Disks>, #[case] goes_on: bool) -> Result<(), TestError> {
    let (producer, consumer) = ("disk".to_owned(), "server".to_owned());
    let claim = claim_state::<Disks>().await?;
    let release = async |made: Disk, edit: fn(Change<Disks>) -> Change<Disks>, is_answered: bool| {
        let basis = claim.state().get(&producer).and_then(Record::basis);
        let producing = Change { basis, ..change(producer.clone(), if basis.is_some() { Action::Update } else { Action::Create }, made.size) };
        let consuming = edit(Change { inputs: [producer.clone()].into(), ..change(consumer.clone(), Action::Create, 0) });
        let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&claim), .. };
        let execution = Graph::new([change("network".to_owned(), Action::Keep, 0), producing, consuming], claim.state().iter())?.execute(&run, async |step| {
            if step.change.address != consumer {
                return Ok(Outputs::new(Some(made.clone())));
            }
            step.submit(step.receipt().copied().unwrap_or_else(Uuid::new_v4)).await?;
            is_answered.ok_or_else(|| ChangeError { address: consumer.clone(), request: None, fault: Fault::Unfinished(Pending::Awaiting("an attachment".to_owned())) })?;
            Ok(Outputs::default())
        });
        Ok::<_, TestError>(execution.await.unfinished.remove(&consumer))
    };
    assert_matches!(release(disk(1), |change| change, false).await?, Some(Unfinished::Pending(_)));
    let open = claim.state().get(&consumer).and_then(Record::open).cloned().ok_or(TestError::Fixture)?;
    let ended = release(Disk { id: id.to_owned(), size: 2 }, edit, true).await?;
    let is_open = matches!(&ended, Some(Unfinished::Failed(TestError::Change(ChangeError { fault: Fault::Open, .. }))));
    let current = claim.state().get(&consumer).and_then(|record| record.current.clone()).map(|request| (request.id, request.receipt, request.inputs));
    let expected = goes_on.then(|| (open.id, open.receipt, BTreeMap::from([(producer.clone(), id.to_owned())])));
    assert_eq!((current, is_open), (expected, !goes_on), "{ended:?}");
    Ok(claim.release().await?)
}

#[tokio::test]
async fn a_prerequisite_can_intend_a_downstream_run_during_the_release() -> Result<(), TestError> {
    let (database, seed) = ("database".to_owned(), "seed".to_owned());
    let claim = claim_state::<TestResources<String, (), Uuid>>().await?;
    let release = Some(claim.id());
    let graph = Graph::new(
        [change(database.clone(), Action::Create, ()), Change {
            dependencies: [(database.clone(), BTreeSet::new())].into(),
            reason: Reason::Required(database.clone()),
            ..change(seed.clone(), Action::Run, ())
        }],
        [],
    )?;
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&claim), release, .. };
    let intended = Cell::new(None);
    let result = graph
        .execute(&run, async |step| {
            if step.change.address == database {
                let mut record = Record::default();
                let request = record.intend(&seed, Action::Run, (), Some(step.request.id), release)?;
                intended.set(Some(request));
                claim.set(seed.clone(), Some(record)).await?;
            }
            Ok::<_, TestError>(Outputs::default())
        })
        .await;
    assert!(result.completed.contains_key(&seed), "{result:?}");
    let state = claim.state();
    let issued = state.get(&database).and_then(Record::basis).ok_or(TestError::Fixture)?;
    let applied = state.get(&seed).and_then(|record| record.current.as_ref()).ok_or(TestError::Fixture)?;
    assert_eq!((Some(applied.id), applied.receipt, &applied.dependencies), (intended.get(), Some(issued), &BTreeSet::from([database])));
    Ok(claim.release().await?)
}

#[tokio::test]
async fn a_change_performed_alone_replaces_no_protected_object() -> Result<(), TestError> {
    let (claim, address) = (claim_state::<TestResources<String, ()>>().await?, "database".to_owned());
    let mut record = Record::default();
    let basis = record.intend(&address, Action::Create, (), None, None)?;
    record.complete(Outputs::default());
    record.protect(true);
    claim.set(address.clone(), Some(record)).await?;
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&claim), .. };
    let replacing = Change { basis: Some(basis), ..change(address, Action::Replace, ()) };
    let refused = replacing.perform(&run, async |_| Ok::<_, TestError>(Outputs::default())).await;
    assert_matches!(refused, Err(TestError::Change(ChangeError { fault: Fault::Invalid(_), .. })));
    Ok(claim.release().await?)
}

#[rstest]
#[case::completed(false, &["index", "ledger", "search", "server"], &["orders"], &[("receipts", "orders")], &["search", "server"])]
#[case::failed(true, &["ledger"], &["orders", "server"], &[("index", "search"), ("receipts", "orders"), ("search", "server")], &["server"])]
#[tokio::test(start_paused = true)]
async fn only_unsettled_parts_run_after_parent_success(
    #[case] fails: bool,
    #[case] successes: &[&str],
    #[case] failures: &[&str],
    #[case] blocked: &[(&str, &str)],
    #[case] attempts: &[&str],
) -> Result<(), TestError> {
    let part = |name: &str| Change { part_of: Some("server".to_owned()), ..change(name.to_owned(), Action::Create, ()) };
    let receipts = Change { dependencies: [("orders".to_owned(), BTreeSet::new())].into(), ..part("receipts") };
    let index = Change { part_of: Some("search".to_owned()), ..part("index") };
    let server = change("server".to_owned(), Action::Create, ());
    let graph = Graph::<TestResources<String, ()>>::new([part("ledger"), part("orders"), receipts, part("search"), index, server], [])?;
    let started = RefCell::new(BTreeSet::new());
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), .. };
    let execution = graph.execute(&run, async |step| {
        started.borrow_mut().insert(step.change.address.clone());
        let parent = step.change.address == "server";
        if parent {
            step.settle_part(&"ledger".to_owned(), Ok(Outputs::default()));
            step.settle_part(&"orders".to_owned(), Err(TestError::Fixture));
            step.settle_part(&"receipts".to_owned(), Ok(Outputs::default()));
            step.settle_part(&"index".to_owned(), Err(TestError::Fixture));
        } else if step.change.address == "search" {
            step.settle_part(&"index".to_owned(), Ok(Outputs::default()));
        }
        (!parent || !fails).then(Outputs::default).ok_or(TestError::Fixture)
    });
    let result = execution.await;
    let blocked_parts = withheld(&result);
    let actual = [failed(&result), result.completed.into_keys().collect(), started.into_inner().into_iter().collect()];
    assert_eq!(actual, [failures, successes, attempts], "failed, completed and started parts");
    assert_eq!(blocked_parts, blocked.iter().map(|&(child, needs)| (child.to_owned(), BTreeMap::from([(needs.to_owned(), Wait::Success)]))).collect());
    Ok(())
}

#[tokio::test]
async fn a_wait_for_the_values_of_a_part_names_the_step_that_issues_them() -> Result<(), TestError> {
    let [server, database, app] = ["server", "database", "app"].map(str::to_owned);
    let part = Change { part_of: Some(server.clone()), ..change(database.clone(), Action::Create, ()) };
    let reader = Change { dependencies: [(database, BTreeSet::from(["login".to_owned()]))].into(), ..change(app.clone(), Action::Create, ()) };
    let graph = Graph::<TestResources<String, ()>>::new([change(server.clone(), Action::Create, ()), part, reader], [])?;
    let waits = Mutex::new(Vec::new());
    let record = |address: &String, event: Event<'_, String, TestError>| match event {
        Event::Waiting { needs, .. } if *address == app => waits.lock().push(needs.into_iter().map(|(producer, wait)| (producer.clone(), wait)).collect::<BTreeMap<_, _>>()),
        _ => (),
    };
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), events: Some(&record), .. };
    let execution = graph.execute(&run, async |_| {
        yield_now().await;
        Err(TestError::Fixture)
    });
    let withheld = withheld(&execution.await).remove(&app);
    let login = BTreeMap::from([(server, Wait::Values(BTreeSet::from(["login".to_owned()])))]);
    assert_eq!((waits.lock().clone(), withheld), (vec![login.clone()], Some(login)));
    Ok(())
}

#[rstest]
#[case::completed("completed", Reading::Value("https://shop".to_owned()))]
#[case::failed("failed", Reading::Failed(BTreeMap::from([("failed".to_owned(), "fixture failed".to_owned())])))]
#[case::pending("pending", Reading::Pending(BTreeMap::from([("pending".to_owned(), Wait::End)])))]
#[case::withheld("withheld", Reading::Pending(BTreeMap::from([("failed".to_owned(), Wait::Success), ("withheld".to_owned(), Wait::End)])))]
#[case::not_awaited("elsewhere", Reading::Unknown)]
#[tokio::test]
async fn a_step_tells_why_an_earlier_value_is_missing(#[case] name: String, #[case] expected: Reading<String, String>) -> Result<(), TestError> {
    let producers = ["completed", "failed", "pending", "withheld"].map(str::to_owned);
    let [completed, failed, pending, withheld] = producers.clone().map(|address| change(address, Action::Create, ()));
    let withheld = Change { dependencies: [("failed".to_owned(), BTreeSet::new())].into(), ..withheld };
    let reader = Change { after: producers.into(), ..change("reader".to_owned(), Action::Create, ()) };
    let graph = Graph::<TestResources<String, (), (), String>>::new([completed, failed, pending, withheld, reader, change("elsewhere".to_owned(), Action::Create, ())], [])?;
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), .. };
    let read = RefCell::new(None);
    let execution = graph.execute(&run, async |step| match step.change.address.as_str() {
        "completed" | "elsewhere" => Ok(Outputs::new("https://shop")),
        "pending" => Err(ChangeError { address: step.change.address.clone(), request: None, fault: Fault::Unfinished(Pending::Awaiting("an approval".to_owned())) }.into()),
        "reader" => {
            read.replace(Some(step.earlier(&name).map(|outputs| outputs.values.clone())));
            Ok(Outputs::default())
        }
        _ => Err(TestError::Fixture),
    });
    let result = execution.await;
    assert_eq!(read.into_inner(), Some(expected), "{result:?}");
    Ok(())
}
