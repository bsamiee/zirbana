use core::{cell::RefCell, num::NonZero, ops::Range, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use futures::{FutureExt, future::OptionFuture};
use proptest::option::weighted;
use proptest::prelude::{prop_assert, prop_assert_eq};
use proptest::{property_test, sample::select};
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;
use zirbana_faults::paused;
use zirbana_provisioning::execution::{ChangeError, Event, Execution, Fault, Outputs, Run};
use zirbana_provisioning::graph::{Action, Change, Graph, Input, Output};

use crate::{TestError, Work, account, change, changes};

// --- [FIXTURES] ------------------------------------------------------------------------

struct Attempt {
    elapsed: Range<Duration>,
    is_idle: bool,
    succeeded: bool,
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn scheduling_respects_dependencies_scope_limits_and_cancellation(
    #[strategy = changes()] plan: Vec<Change<usize, Work>>,
    #[strategy = select(vec![1, 2, 64])] limit: usize,
    #[strategy = weighted(0.3, 0_u64..8)] stopped: Option<u64>,
) {
    let graph = Graph::new(plan.iter().rev().cloned(), [])?;
    let attempts = RefCell::new(BTreeMap::new());
    let Execution { completed, failed, withheld } = paused(async {
        let (began, stop) = (Instant::now(), CancellationToken::new());
        let run = Run { limit: NonZero::new(limit).unwrap_or(NonZero::<usize>::MIN), stop: stop.clone(), .. };
        let running = graph.execute(&run, async |step, work| {
            let (started, delay) = (began.elapsed(), sleep(Duration::from_secs(work.seconds)));
            let waited = if work.is_idle { step.idle(delay).await } else { delay.map(Ok).await };
            let succeeded = waited.is_ok() && !work.is_failing;
            attempts.borrow_mut().insert(step.change.address, Attempt { elapsed: started..began.elapsed(), is_idle: work.is_idle, succeeded });
            succeeded.then(Outputs::default).ok_or_else(|| ChangeError { address: step.change.address, request: None, fault: Fault::Rejected(String::new()) })
        });
        let cancel = async |seconds| {
            sleep(Duration::from_secs(seconds) + Duration::from_millis(500)).await;
            stop.cancel();
        };
        tokio::join!(running, OptionFuture::from(stopped.map(cancel))).0
    })?;
    let attempts = attempts.into_inner();
    let mut outcomes = BTreeMap::<usize, (bool, Duration)>::new();
    for change in &plan {
        let address = change.address;
        let missing = change.dependencies.iter().copied().filter(|need| outcomes.get(need).is_none_or(|(succeeded, _)| !succeeded)).collect::<BTreeSet<_>>();
        let ready = change.dependencies.union(&change.after).filter_map(|before| outcomes.get(before)).map(|(_, end)| *end).max().unwrap_or_default();
        let outcome = match attempts.get(&address) {
            Some(attempt) => {
                let started = attempt.elapsed.start;
                prop_assert!(missing.is_empty() && change.action != Action::Keep, "{} ran without {:?}", address, missing);
                prop_assert!(started == ready || (started > ready && limit < 64), "{} started at {:?}, ready at {:?}", address, started, ready);
                prop_assert!(stopped.is_none_or(|seconds| started <= Duration::from_secs(seconds)), "{} started at {:?} after cancellation", address, started);
                (attempt.succeeded, attempt.elapsed.end)
            }
            None => {
                let kept = change.action == Action::Keep && missing.is_empty();
                prop_assert_eq!(withheld.get(&address), (!kept).then_some(&missing), "dependencies of {}", address);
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
async fn consumers_read_secrets_while_plans_events_and_results_hide_them() -> Result<(), TestError> {
    let secret = || SecretString::from("correct horse");
    let password = Change { outputs: [("password".to_owned(), Output::secret())].into(), ..change("password".to_owned(), Action::Create, ()) };
    let database = Change { inputs: [("password".to_owned(), Input::of::<SecretString>("password".to_owned(), "password"))].into(), ..change("database".to_owned(), Action::Create, ()) };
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
#[case::completed(false, &["ledger", "search", "server"], &["orders"], &[], &["search", "server"])]
#[case::failed(true, &["ledger"], &["orders", "server"], &["search"], &["server"])]
#[tokio::test(start_paused = true)]
async fn only_unsettled_parts_run_after_parent_success(
    #[case] fails: bool,
    #[case] successes: &[&str],
    #[case] failures: &[&str],
    #[case] blocked: &[&str],
    #[case] attempts: &[&str],
) -> Result<(), TestError> {
    let part = |name: &str| Change { part_of: Some("server".to_owned()), ..change(name.to_owned(), Action::Create, ()) };
    let graph = Graph::new([part("ledger"), part("orders"), part("search"), change("server".to_owned(), Action::Create, ())], [])?;
    let started = RefCell::new(BTreeSet::new());
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), .. };
    let execution = graph.execute(&run, async |step, ()| {
        started.borrow_mut().insert(step.change.address.clone());
        let parent = step.change.address == "server";
        if parent {
            step.settle_part(&"ledger".to_owned(), Ok(Outputs::default()));
            step.settle_part(&"orders".to_owned(), Err(TestError::Fixture));
        }
        (!parent || !fails).then(Outputs::default).ok_or(TestError::Fixture)
    });
    let Execution { completed, failed, withheld } = execution.await;
    let actual = [completed.into_keys().collect::<Vec<_>>(), failed.into_keys().collect(), withheld.into_keys().collect(), started.into_inner().into_iter().collect()];
    assert_eq!(actual, [successes, failures, blocked, attempts], "completed, failed, withheld and started parts");
    Ok(())
}
