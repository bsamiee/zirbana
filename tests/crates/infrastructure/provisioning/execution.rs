use core::cell::RefCell;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, PoisonError};

use futures::FutureExt;
use jiff::SignedDuration;
use proptest::option::weighted;
use proptest::prelude::{prop_assert, prop_assert_eq};
use proptest::property_test;
use proptest::sample::select;
use secrecy::{ExposeSecret, SecretString};
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;
use zirbana_faults::paused;
use zirbana_provisioning::execution::{ChangeError, Event, Execution, Fault, Outputs, Run};
use zirbana_provisioning::graph::{Action, Change, Graph, Input, Output};

use crate::{Failed, Node, Work, account, change, changes, earlier, nodes};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Ran {
    from: Duration,
    to: Duration,
    work: Work,
    is_done: bool,
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_graph_runs_as_reviewed_within_its_limits_and_starts_nothing_once_stopped(
    #[strategy = nodes()] nodes: Vec<Node>,
    #[strategy = select(vec![1, 2, 64])] limit: usize,
    #[strategy = weighted(0.3, 0_u64..8)] stopped: Option<u64>,
) {
    let (graph, ran) = (Graph::new(changes(&nodes), [])?, RefCell::new(BTreeMap::<usize, Ran>::new()));
    let Execution { completed, failed, withheld } = paused(async {
        let (began, stop) = (Instant::now(), CancellationToken::new());
        let run = Run { limit: NonZero::new(limit).unwrap_or(NonZero::<usize>::MIN), stop: stop.clone(), .. };
        let running = graph.execute(&run, async |step, work| {
            let (from, working) = (began.elapsed(), sleep(Duration::from_secs(work.seconds)));
            let waited = if work.is_idle { step.idle(working).await } else { working.map(Ok).await };
            let done = Ran { from, to: began.elapsed(), work, is_done: waited.is_ok() && !work.is_failing };
            ran.borrow_mut().insert(step.change.address, done);
            done.is_done.then(Outputs::default).ok_or_else(|| ChangeError { address: step.change.address, request: None, fault: Fault::Rejected(String::new()) })
        });
        let stopping = async {
            sleep(Duration::from_secs(stopped.unwrap_or(1_000)) + Duration::from_millis(500)).await;
            stop.cancel();
        };
        tokio::join!(running, stopping).0
    })?;
    let ran = ran.into_inner();
    let mut ended = BTreeMap::<usize, (bool, Duration)>::new();
    for (position, node) in nodes.iter().enumerate() {
        let (needs, after) = (earlier(&node.needs, position), earlier(&node.after, position));
        let missing = needs.iter().copied().filter(|need| ended.get(need).is_none_or(|(is_done, _)| !is_done)).collect::<BTreeSet<_>>();
        let ready = needs.union(&after).filter_map(|before| ended.get(before)).map(|(_, end)| *end).max().unwrap_or_default();
        let end = if let Some(run) = ran.get(&position) {
            prop_assert!(missing.is_empty() && !node.is_kept, "{} ran without {:?}", position, missing);
            prop_assert!(run.from == ready || (run.from > ready && limit < 64), "{} started at {:?} and could at {:?}", position, run.from, ready);
            prop_assert!(stopped.is_none_or(|seconds| run.from <= Duration::from_secs(seconds)), "{} started at {:?}, after the stop", position, run.from);
            (run.is_done, run.to)
        } else {
            let is_kept = node.is_kept && missing.is_empty();
            prop_assert_eq!(withheld.get(&position), (!is_kept).then_some(&missing), "what {} waits for", position);
            prop_assert!(is_kept || !missing.is_empty() || stopped.is_some(), "{} never started", position);
            (is_kept, ready)
        };
        ended.insert(position, end);
    }
    let done = |wanted: bool| ended.iter().filter(|(position, (is_done, _))| *is_done == wanted && !withheld.contains_key(position)).map(|(position, _)| *position).collect::<Vec<_>>();
    prop_assert_eq!((completed.into_keys().collect::<Vec<_>>(), failed.into_keys().collect::<Vec<_>>()), (done(true), done(false)));
    let beside = |position: usize, at: Duration| ran.iter().filter(|(other, run)| account(**other) == account(position) && !run.work.is_idle && run.from <= at && at < run.to).count();
    let most = ran.iter().map(|(position, run)| beside(*position, run.from)).max();
    prop_assert!(most <= Some(limit), "{:?} at work in one scope", most);
}

#[tokio::test]
async fn a_secret_reaches_the_change_that_reads_it_and_no_output_of_the_run() -> Result<(), Failed> {
    let secret = || SecretString::from("correct horse");
    let password = Change { outputs: [("password".to_owned(), Output::secret())].into(), ..change("password".to_owned(), Action::Create, ()) };
    let database = Change { inputs: [("password".to_owned(), Input::of::<SecretString>("password".to_owned(), "password"))].into(), ..change("database".to_owned(), Action::Create, ()) };
    let graph = Graph::new([database, password], [])?;
    let (seen, read) = (Mutex::new(vec![format!("{graph}{graph:?}")]), RefCell::new(None));
    let tell = |address: &String, event: Event<'_, String, Failed>| seen.lock().unwrap_or_else(PoisonError::into_inner).push(format!("{address} {event:?}"));
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), events: Some(&tell), .. };
    let execution = graph.execute(&run, async |step, ()| {
        if step.change.outputs.is_empty() {
            read.replace(Some(step.secret("password")?.expose_secret().to_owned()));
        }
        tell(&step.change.address, Event::Submitted { object: Some(&format!("{step:?}")) });
        Ok(Outputs::default().with_secret("password", secret()))
    });
    let ended = execution.await;
    let shown = format!("{:?}{ended:?}", seen.lock().unwrap_or_else(PoisonError::into_inner));
    assert_eq!((read.into_inner().as_deref(), shown.contains(secret().expose_secret())), (Some("correct horse"), false), "{shown}");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_part_ends_with_its_whole_and_one_left_open_runs_by_itself_or_not_at_all() -> Result<(), Failed> {
    for is_failing in [false, true] {
        let part = |name: &str| Change { part_of: Some("server".to_owned()), ..change(name.to_owned(), Action::Create, ()) };
        let graph = Graph::new([part("ledger"), part("orders"), part("search"), change("server".to_owned(), Action::Create, ())], [])?;
        let ran = RefCell::new(BTreeSet::new());
        let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), .. };
        let execution = graph.execute(&run, async |step, ()| {
            ran.borrow_mut().insert(step.change.address.clone());
            if step.change.address == "server" {
                step.settle_part(&"ledger".to_owned(), Ok(Outputs::default()));
                step.settle_part(&"orders".to_owned(), Err(Failed::Drawn));
            }
            (step.change.address != "server" || !is_failing).then(Outputs::default).ok_or(Failed::Drawn)
        });
        let Execution { completed, failed, withheld } = execution.await;
        let ended = [completed.into_keys().collect::<Vec<_>>(), failed.into_keys().collect(), withheld.into_keys().collect(), ran.into_inner().into_iter().collect()];
        let expected: [&[&str]; 4] = if is_failing { [&["ledger"], &["orders", "server"], &["search"], &["server"]] } else { [&["ledger", "search", "server"], &["orders"], &[], &["search", "server"]] };
        assert_eq!(ended, expected, "completed, failed, withheld and started, where the whole fails: {is_failing}");
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_change_waits_no_longer_than_its_own_limit() -> Result<(), Failed> {
    let slow = Change { within: Some(SignedDuration::from_secs(60)), ..change("slow".to_owned(), Action::Run, ()) };
    let graph = Graph::new([slow, change("slower".to_owned(), Action::Run, ())], [])?;
    let run = Run { limit: NonZero::<usize>::MIN, stop: CancellationToken::new(), .. };
    let began = Instant::now();
    let ended = graph.execute(&run, async |step, ()| {
        step.idle(sleep(Duration::from_secs(90))).await?;
        Ok::<_, Failed>(Outputs::default())
    });
    let ended = ended.await;
    assert_eq!((ended.failed.into_keys().collect::<Vec<_>>(), ended.completed.into_keys().collect::<Vec<_>>(), began.elapsed().as_secs()), (vec!["slow".to_owned()], vec!["slower".to_owned()], 90));
    Ok(())
}
