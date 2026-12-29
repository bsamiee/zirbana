use core::cell::{Cell, RefCell};
use core::sync::atomic::{AtomicBool, Ordering};
use core::{assert_matches, future::ready, num::NonZero, ops::Range, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use futures::{FutureExt, future::OptionFuture};
use proptest::option::weighted;
use proptest::prelude::{prop_assert, prop_assert_eq};
use proptest::{property_test, sample::select};
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;
use tokio::task::yield_now;
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana_faults::paused;
use zirbana_provisioning::errors::{ChangeError, Fault, StepError, Unusable};
use zirbana_provisioning::execution::{Event, Execution, Run};
use zirbana_provisioning::graph::{Action, Change, Graph, Input, Reason, Wait};
use zirbana_provisioning::outputs::{Output, Outputs, Reading};
use zirbana_provisioning::record::Record;
use zirbana_state::{Scope, StateFailure};
use zirbana_state_tests::{Memory, holder, over};

use crate::{TestError, Work, account, change, changes};

// --- [FIXTURES] ------------------------------------------------------------------------

struct Attempt {
    elapsed: Range<Duration>,
    is_idle: bool,
    succeeded: bool,
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn scheduling_respects_dependencies_scope_limits_cancellation_and_draining(
    #[strategy = changes()] plan: Vec<Change<usize, Work>>,
    #[strategy = select(vec![1, 2, 64])] limit: usize,
    #[strategy = weighted(0.5, (0_u64..8).prop_map(|seconds| Duration::from_secs(seconds) + Duration::from_millis(500)))] stopped: Option<Duration>,
    drains: bool,
) {
    let graph = Graph::new(plan.iter().rev().cloned(), [])?;
    let attempts = RefCell::new(BTreeMap::new());
    let Execution { completed, failed, withheld } = paused(async {
        let (began, stop) = (Instant::now(), CancellationToken::new());
        let halt = if drains { CancellationToken::new() } else { stop.clone() };
        let run = Run { limit: NonZero::new(limit).unwrap_or(NonZero::<usize>::MIN), stop: halt, drain: Some(stop.clone()), .. };
        let running = graph.execute(&run, async |step, work| {
            let (started, delay) = (began.elapsed(), sleep(Duration::from_secs(work.seconds)));
            let waited = if work.is_idle { step.idle(delay).await } else { delay.map(Ok).await };
            let succeeded = waited.is_ok() && !work.is_failing;
            attempts.borrow_mut().insert(step.change.address, Attempt { elapsed: started..began.elapsed(), is_idle: work.is_idle, succeeded });
            succeeded.then(Outputs::default).ok_or_else(|| ChangeError { address: step.change.address, request: None, fault: Fault::Rejected(String::new()) })
        });
        let cancel = async |after| {
            sleep(after).await;
            stop.cancel();
        };
        tokio::join!(running, OptionFuture::from(stopped.map(cancel))).0
    })?;
    let attempts = attempts.into_inner();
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
    prop_assert_eq!((completed.into_keys().collect::<Vec<_>>(), failed.into_keys().collect::<Vec<_>>()), (expected(true), expected(false)));
    let concurrent =
        |(address, attempt): (&usize, &Attempt)| attempts.iter().filter(|(other, run)| account(**other) == account(*address) && !run.is_idle && run.elapsed.contains(&attempt.elapsed.start)).count();
    let peak = attempts.iter().map(concurrent).max();
    prop_assert!(peak <= Some(limit), "{:?} concurrent changes in one scope", peak);
}

#[tokio::test]
async fn cancellation_on_start_prevents_dispatch_without_a_ledger() -> Result<(), TestError> {
    let address = "install".to_owned();
    let graph = Graph::new([change(address.clone(), Action::Run, ())], [])?;
    let stop = CancellationToken::new();
    let cancel = |_: &String, event: Event<'_, String, TestError>| {
        if matches!(event, Event::Started { .. }) {
            stop.cancel();
        }
    };
    let run = Run { limit: NonZero::<usize>::MIN, stop: stop.clone(), events: Some(&cancel), .. };
    let dispatched = Cell::new(false);
    let result = graph
        .execute(&run, async |_, ()| {
            dispatched.set(true);
            Ok(Outputs::default())
        })
        .await;
    assert_eq!((dispatched.get(), result.withheld), (false, BTreeMap::from([(address, BTreeMap::new())])), "{:?}", result.failed);
    Ok(())
}

#[rstest]
#[case::without_a_receipt(false, &["admit", "bounded", "idle", "pause", "remaining", "submit"])]
#[case::with_a_receipt(true, &["admit", "idle", "pause"])]
#[tokio::test(start_paused = true)]
async fn a_draining_run_leaves_a_step_only_what_its_receipt_names(#[case] is_sent: bool, #[case] stopped: &[&str]) -> Result<(), TestError> {
    let address = "publish".to_owned();
    let graph = Graph::new([change(address.clone(), Action::Run, ())], [])?;
    let (drain, has_waited, answers) = (CancellationToken::new(), AtomicBool::new(false), RefCell::new(BTreeMap::new()));
    let watch = |_: &String, event: Event<'_, String, TestError>| _ = has_waited.fetch_or(matches!(event, Event::Waiting { .. }), Ordering::Relaxed);
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), drain: Some(drain.clone()), events: Some(&watch), .. };
    let execution = graph.execute(&run, async |step, ()| {
        if is_sent {
            step.submit(&"sent").await?;
        }
        drain.cancel();
        let asked = [
            ("admit", step.admit().await.map(drop)),
            ("remaining", step.remaining().map(drop)),
            ("bounded", step.bounded(ready(())).await),
            ("submit", step.submit(&"answered").await),
            ("pause", step.pause(Duration::from_secs(1)).await),
            ("idle", step.idle(ready(())).await),
        ];
        answers.replace(asked.into_iter().filter_map(|(operation, answer)| Some((operation, answer.err()?.is_stopped()))).collect());
        Ok(Outputs::default())
    });
    let result = execution.await;
    let expected = stopped.iter().map(|operation| (*operation, true)).collect::<BTreeMap<_, _>>();
    assert_eq!((answers.into_inner(), has_waited.into_inner(), result.completed.contains_key(&address)), (expected, false, true), "{result:?}");
    Ok(())
}

#[rstest]
#[case::before_dispatch(false)]
#[case::while_idle(true)]
#[tokio::test]
async fn takeover_prevents_dispatch_even_for_unrecorded_work(#[case] while_idle: bool) -> Result<(), TestError> {
    let environment = over(Memory::default());
    let claim = environment.claim::<String, Record<String>>(Scope::everything(), &holder("ann")).await?;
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
    let installing = graph.execute(&run, async |step, ()| {
        if while_idle {
            step.idle(Box::pin(environment.take_over(&Scope::everything()))).await??;
        }
        dispatched.set(true);
        Ok::<_, TestError>(Outputs::default())
    });
    let result = Box::pin(installing).await;
    assert_matches!(
        (dispatched.get(), result.failed.get(&install)),
        (false, Some(TestError::Change(ChangeError { fault: Fault::Unrecorded(source), .. }))) if matches!(source.downcast_ref(), Some(StateFailure::Ended { .. })),
        "{result:?}"
    );
    assert_eq!(result.withheld, BTreeMap::from([(publish, BTreeMap::from([(install, Wait::Success)]))]));
    Ok(())
}

#[tokio::test]
async fn consumers_read_secrets_while_plans_events_and_results_hide_them() -> Result<(), TestError> {
    let secret = || SecretString::from("correct horse");
    let password = Change { outputs: [("password".to_owned(), Output::Secret)].into(), ..change("password".to_owned(), Action::Create, ()) };
    let database = Change { inputs: [("password".to_owned(), Input::secret("password".to_owned(), "password"))].into(), ..change("database".to_owned(), Action::Create, ()) };
    let graph = Graph::new([database, password], [])?;
    let (log, read) = (Mutex::new(vec![format!("{graph}{graph:?}")]), RefCell::new(None));
    let record = |address: &String, event: Event<'_, String, TestError>| log.lock().push(format!("{address} {event:?}"));
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), events: Some(&record), .. };
    let execution = graph.execute(&run, async |step, ()| {
        if step.change.outputs.is_empty() {
            read.replace(Some(step.secret("password")?.expose_secret().to_owned()));
        }
        record(&step.change.address, Event::Submitted { object: Some(&format!("{step:?}")) });
        Ok(Outputs::default().with_secret("password", secret()))
    });
    let result = execution.await;
    let shown = format!("{:?}{result:?}", log.lock());
    assert_eq!((read.into_inner().as_deref(), shown.contains(secret().expose_secret())), (Some("correct horse"), false), "{shown}");
    Ok(())
}

#[rstest]
#[case::public_instead_of_secret(Output::Secret, Outputs::default().with("value", &"plain")?)]
#[case::secret_instead_of_public(Output::of::<String>(), Outputs::default().with_secret("value", SecretString::from("secret")))]
#[case::both_channels(Output::Secret, Outputs::default().with("value", &"plain")?.with_secret("value", SecretString::from("secret")))]
#[case::missing(Output::of::<String>(), Outputs::default())]
#[tokio::test]
async fn invalid_outputs_prevent_dependent_effects(
    #[case] output: Output,
    #[case] supplied: Outputs,
    #[values(None, Some(Action::Keep), Some(Action::Create))] recorded: Option<Action>,
) -> Result<(), TestError> {
    let (producer, consumer) = ("producer".to_owned(), "consumer".to_owned());
    let input = Input { producer: producer.clone(), name: "value".to_owned(), output: output.clone() };
    let claim = over(Memory::default()).claim::<String, Record<String>>(Scope::everything(), &holder("ann")).await?;
    let basis = if let Some(action) = recorded {
        let mut record = Record::default();
        let id = record.intend(&producer, Action::Create, Value::Null, Value::Null, None)?;
        record.complete(supplied.clone());
        claim.set(producer.clone(), Some(record)).await?;
        (action == Action::Keep).then_some(id)
    } else {
        None
    };
    let graph = Graph::new(
        [Change { basis, outputs: [(input.name.clone(), output)].into(), ..change(producer.clone(), recorded.unwrap_or(Action::Create), ()) }, Change {
            inputs: [("bound".to_owned(), input)].into(),
            ..change(consumer.clone(), Action::Create, ())
        }],
        claim.state().iter(),
    )?;
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), records: Some(&claim), .. };
    let result = graph.execute(&run, async |step, ()| (recorded.is_none() && step.change.address == producer).then(|| supplied.clone()).ok_or(TestError::Fixture)).await;
    assert_matches!(
        result.failed.get(&producer),
        Some(TestError::Change(ChangeError { address, fault: Fault::Unusable { name, source: source @ (Unusable::Missing | Unusable::Visibility) }, .. }))
            if address == &producer && name == "value" && matches!(source, Unusable::Missing) == (supplied == Outputs::default()),
        "{result:?}"
    );
    let wait = Wait::Values(BTreeSet::from(["value".to_owned()]));
    assert_eq!(result.withheld, BTreeMap::from([(consumer, BTreeMap::from([(producer, wait)]))]), "{:?}", result.failed);
    Ok(claim.release().await?)
}

#[tokio::test]
async fn a_prerequisite_can_intend_a_downstream_run_during_the_release() -> Result<(), TestError> {
    let (database, seed) = ("database".to_owned(), "seed".to_owned());
    let claim = over(Memory::default()).claim::<String, Record<String>>(Scope::everything(), &holder("ann")).await?;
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
        .execute(&run, async |step, ()| {
            if step.change.address == database {
                let mut record = Record::default();
                let request = record.intend(&seed, Action::Run, Value::Null, serde_json::to_value(step.request.id)?, release)?;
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
    let receipt = applied.receipt::<Uuid>().map_err(serde_path_to_error::Error::into_inner)?;
    assert_eq!((Some(applied.id), receipt, &applied.dependencies), (intended.get(), Some(issued), &BTreeSet::from([database])));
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
    let graph = Graph::new([part("ledger"), part("orders"), receipts, part("search"), index, change("server".to_owned(), Action::Create, ())], [])?;
    let started = RefCell::new(BTreeSet::new());
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), .. };
    let execution = graph.execute(&run, async |step, ()| {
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
    let Execution { completed, failed, withheld } = execution.await;
    let actual = [completed.into_keys().collect::<Vec<_>>(), failed.into_keys().collect(), started.into_inner().into_iter().collect()];
    assert_eq!(actual, [successes, failures, attempts], "completed, failed and started parts");
    assert_eq!(withheld, blocked.iter().map(|&(child, needs)| (child.to_owned(), BTreeMap::from([(needs.to_owned(), Wait::Success)]))).collect());
    Ok(())
}

#[tokio::test]
async fn a_wait_for_the_values_of_a_part_names_the_step_that_issues_them() -> Result<(), TestError> {
    let [server, database, app] = ["server", "database", "app"].map(str::to_owned);
    let part = Change { part_of: Some(server.clone()), ..change(database.clone(), Action::Create, ()) };
    let reader = Change { dependencies: [(database, BTreeSet::from(["login".to_owned()]))].into(), ..change(app.clone(), Action::Create, ()) };
    let graph = Graph::new([change(server.clone(), Action::Create, ()), part, reader], [])?;
    let waits = Mutex::new(Vec::new());
    let record = |address: &String, event: Event<'_, String, TestError>| match event {
        Event::Waiting { needs, .. } if *address == app => waits.lock().push(needs.into_iter().map(|(producer, wait)| (producer.clone(), wait)).collect::<BTreeMap<_, _>>()),
        _ => (),
    };
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), events: Some(&record), .. };
    let execution = graph.execute(&run, async |_, ()| {
        yield_now().await;
        Err(TestError::Fixture)
    });
    let withheld = execution.await.withheld.remove(&app);
    let login = BTreeMap::from([(server, Wait::Values(BTreeSet::from(["login".to_owned()])))]);
    assert_eq!((waits.lock().clone(), withheld), (vec![login.clone()], Some(login)));
    Ok(())
}

#[rstest]
#[case::value("url", Reading::Value("https://shop".to_owned()))]
#[case::null("certificate", Reading::Absent)]
#[case::no_such_output("port", Reading::Unknown)]
#[case::failed("failed", Reading::Failed(BTreeMap::from([("failed".to_owned(), "fixture failed".to_owned())])))]
#[case::withheld("withheld", Reading::Pending(BTreeMap::from([("failed".to_owned(), Wait::Success), ("withheld".to_owned(), Wait::End)])))]
#[tokio::test]
async fn a_step_tells_why_an_earlier_value_is_missing(#[case] name: &str, #[case] expected: Reading<String, String>) -> Result<(), TestError> {
    let producers = ["route", "failed", "withheld"].map(str::to_owned);
    let [route, failed, withheld] = producers.clone().map(|address| change(address, Action::Create, ()));
    let withheld = Change { dependencies: [("failed".to_owned(), BTreeSet::new())].into(), ..withheld };
    let reader = Change { after: producers.clone().into(), ..change("reader".to_owned(), Action::Create, ()) };
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), .. };
    let read = RefCell::new(None);
    let source = producers.into_iter().find(|address| address == name).unwrap_or_else(|| "route".to_owned());
    let execution = Graph::new([route, failed, withheld, reader], [])?.execute(&run, async |step, ()| match step.change.address.as_str() {
        "route" => Ok(Outputs::default().with("url", &"https://shop")?.with("certificate", &Value::Null)?),
        "reader" => {
            read.replace(Some(step.earlier::<String>(&source, name)?));
            Ok(Outputs::default())
        }
        _ => Err(TestError::Fixture),
    });
    let result = execution.await;
    assert_eq!(read.into_inner(), Some(expected), "{result:?}");
    Ok(())
}
