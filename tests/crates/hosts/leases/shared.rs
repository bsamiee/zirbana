use core::cell::RefCell;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};

use futures::{FutureExt, StreamExt, stream};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::select;
use proptest::{option, property_test};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, duplex};
use tokio::runtime::Builder;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::{Instant, sleep, timeout};
use tokio_stream::wrappers::UnboundedReceiverStream;
use zirbana_leases::server::{Policy, Stop, serve};
use zirbana_leases::{Client, LeaseError, LeaseKey, LeaseState, ReleaseMode, Status};

// --- [FIXTURES] ------------------------------------------------------------------------

const TICK: u64 = 100;
const GRACE: u64 = 270;
const IDLE: u64 = 50;
const PEERS: usize = 3;
const REASON: &str = "the folder is busy";

#[derive(Debug, Clone, Copy)]
enum Call {
    Hold(Option<u64>),
    Renew(u64),
    Release(ReleaseMode),
}

#[derive(Debug, Clone)]
enum Step {
    Ask(LeaseKey, Call),
    Cancel,
    Leave,
    Settle(bool),
    FailAccept(ErrorKind),
}

fn steps() -> impl Strategy<Value = Vec<(usize, Step, u64)>> {
    let lasts = || select(vec![40_u64, 140, 440]);
    let release = select(vec![ReleaseMode::Grace, ReleaseMode::Immediate, ReleaseMode::Timed]);
    let call = prop_oneof![6 => option::weighted(0.3, lasts()).prop_map(Call::Hold), 1 => lasts().prop_map(Call::Renew), 4 => release.prop_map(Call::Release)];
    let step = prop_oneof![
        8 => ("[abc]".prop_filter_map("a key", |text| LeaseKey::try_new(text).ok()), call).prop_map(|(key, call)| Step::Ask(key, call)),
        2 => Just(Step::Cancel),
        2 => Just(Step::Leave),
        4 => any::<bool>().prop_map(Step::Settle),
        1 => select(vec![ErrorKind::NetworkUnreachable, ErrorKind::OutOfMemory]).prop_map(Step::FailAccept),
    ];
    vec((0..PEERS, step, 1_u64..4), 1..40)
}

#[derive(Debug, Default)]
struct Use {
    holders: BTreeSet<usize>,
    limit: Option<u64>,
    grace: Option<u64>,
    owed: bool,
    cleaning: Option<u64>,
    failures: u32,
    waiting: Vec<(u64, usize, Call)>,
}

impl Use {
    fn hold(&mut self, who: usize, lasts: Option<u64>, now: u64) {
        self.limit = self.limit.max(lasts.map(|lasts| now + lasts));
        self.holders.extend(lasts.is_none().then_some(who));
    }

    fn leave(&mut self, who: usize, until: u64) -> bool {
        let is_left = self.holders.remove(&who);
        self.grace = if is_left { Some(until) } else { self.grace };
        is_left
    }

    fn due(&self) -> Option<u64> { self.limit.max(self.grace).filter(|_| self.holders.is_empty()) }

    fn is_due(&self, at: u64) -> bool { self.due().is_some_and(|due| due <= at) }
}

#[derive(Debug, Default)]
struct Model {
    now: u64,
    uses: BTreeMap<LeaseKey, Use>,
    answers: Vec<(u64, Result<(), i64>)>,
    cleaned: BTreeSet<(u64, LeaseKey)>,
}

impl Model {
    fn ask(&mut self, id: u64, who: usize, key: LeaseKey, call: Call) {
        let now = self.now;
        let held = self.uses.entry(key).or_default();
        let is_limited = held.limit > Some(now);
        let is_taken = match call {
            Call::Hold(_) if held.owed => {
                held.grace = held.grace.or(held.cleaning.is_none().then_some(now));
                return held.waiting.push((id, who, call));
            }
            Call::Hold(lasts) => {
                held.hold(who, lasts, now);
                true
            }
            Call::Renew(lasts) => {
                held.limit = held.limit.max(is_limited.then_some(now + lasts));
                is_limited
            }
            Call::Release(ReleaseMode::Grace) => held.leave(who, now + GRACE),
            Call::Release(ReleaseMode::Immediate) => held.leave(who, now),
            Call::Release(ReleaseMode::Timed) => {
                (held.limit, held.grace) = if is_limited { (None, Some(now)) } else { (held.limit, held.grace) };
                is_limited
            }
        };
        if is_taken && held.due() == Some(now) {
            (held.owed, held.limit) = (true, None);
            held.waiting.push((id, who, call));
        } else {
            self.answers.push((id, is_taken.ok_or(-32602)));
        }
    }

    fn cancel(&mut self, who: usize) -> Option<u64> {
        let (id, ..) = self.uses.values_mut().find_map(|held| held.waiting.extract_if(.., |(_, waiter, _)| *waiter == who).next())?;
        self.answers.push((id, Err(-32800)));
        Some(id)
    }

    fn leave(&mut self, who: usize) {
        self.uses.values_mut().for_each(|held| {
            held.waiting.retain(|(_, waiter, _)| *waiter != who);
            held.leave(who, self.now + GRACE);
        });
    }

    fn settle(&mut self, passes: bool) -> Option<(u64, LeaseKey)> {
        let start = self.uses.iter().filter_map(|(key, held)| Some((held.cleaning?, key.clone()))).min()?;
        let Use { waiting, failures, .. } = self.uses.remove(&start.1)?;
        let mut next = if passes { Use::default() } else { Use { owed: true, failures: failures + 1, ..Use::default() } };
        if passes {
            waiting.iter().filter_map(|&(_, who, call)| if let Call::Hold(lasts) = call { Some((who, lasts)) } else { None }).for_each(|(who, lasts)| next.hold(who, lasts, self.now));
        }
        self.answers.extend(waiting.into_iter().map(|(id, ..)| (id, passes.ok_or(-32603))));
        self.uses.insert(start.1.clone(), next);
        Some(start)
    }

    fn pass(&mut self, time: u64, concurrency: usize) {
        let later = self.now + time;
        while self.uses.values().filter(|held| held.cleaning.is_some()).count() < concurrency
            && let Some((key, held)) = self.uses.iter_mut().filter(|(_, held)| held.is_due(later)).min_by_key(|(_, held)| held.due())
        {
            let start = held.due().max(Some(self.now));
            (held.owed, held.limit, held.grace, held.cleaning) = (true, None, None, start);
            self.cleaned.extend(start.map(|at| (at, key.clone())));
        }
        self.now = later;
    }

    fn stop(&mut self) {
        let standing = self.leases();
        self.uses.retain(|key, _| standing.contains_key(key));
        self.uses.values_mut().for_each(|held| held.waiting.clear());
    }

    fn leases(&self) -> BTreeMap<LeaseKey, LeaseState> {
        let states = self.uses.iter().filter_map(|(key, held)| {
            let limit = held.limit.and_then(|at| at.checked_sub(self.now)).filter(|left| *left > 0);
            let waiters = held.waiting.iter().filter(|(.., call)| matches!(call, Call::Hold(_))).count();
            let state = match held.cleaning {
                Some(_) => LeaseState::Cleaning { waiters },
                None if held.is_due(self.now) => LeaseState::Queued { waiters },
                None if held.owed => LeaseState::Failed { attempts: held.failures, reason: REASON.to_owned() },
                None if limit.is_some() || !held.holders.is_empty() => LeaseState::Held { holders: held.holders.len(), expires_in_ms: limit },
                None => LeaseState::Grace { expires_in_ms: Some(held.due()? - self.now) },
            };
            Some((key.clone(), state))
        });
        states.collect()
    }
}

fn request(id: u64, key: &LeaseKey, call: Call) -> String {
    let (method, field, value) = match call {
        Call::Hold(lasts) => ("hold", "ttl_ms", json!(lasts)),
        Call::Renew(lasts) => ("renew", "ttl_ms", json!(lasts)),
        Call::Release(mode) => ("release", "mode", json!(mode)),
    };
    format!("{}\n", json!({"jsonrpc": "2.0", "id": id, "method": method, "params": {"key": key, field: value}}))
}

fn answers(peers: &mut [Lines<BufReader<DuplexStream>>]) -> Result<Vec<(u64, Result<(), i64>)>, Box<dyn Error>> {
    let lines = peers.iter_mut().flat_map(|peer| iter::from_fn(move || peer.next_line().now_or_never()));
    let answers = lines.map(|line| {
        let reply = line?.ok_or("the server closed a live connection")?.parse::<Value>()?;
        let id = reply.get("id").and_then(Value::as_u64).ok_or("an answer to no request")?;
        Ok((id, reply.pointer("/error/code").and_then(Value::as_i64).map_or(Ok(()), Err)))
    });
    answers.collect()
}

async fn follow(steps: Vec<(usize, Step, u64)>, concurrency: NonZero<usize>, shutdown: bool, passes: bool) -> Result<(), Box<dyn Error>> {
    let (started, stopping, cleanups) = (Instant::now(), Notify::new(), RefCell::new(BTreeMap::<(u64, LeaseKey), Option<oneshot::Sender<bool>>>::new()));
    let at = || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let policy = Policy { grace: Duration::from_millis(GRACE), idle: Some(Duration::from_millis(IDLE)), cleanup_concurrency: concurrency, .. };
    let clean = async |key: &LeaseKey| {
        let (finish, finished) = oneshot::channel();
        cleanups.borrow_mut().insert((at(), key.clone()), Some(finish));
        finished.await.unwrap_or_default().ok_or_else(|| io::Error::other(REASON))
    };
    let finish = |start: Option<(u64, LeaseKey)>, is_clean| start.is_none_or(|start| cleanups.borrow_mut().get_mut(&start).and_then(Option::take).is_some_and(|finish| finish.send(is_clean).is_ok()));
    let (dial, dialled) = mpsc::unbounded_channel();
    let connect = || {
        let (near, far) = duplex(4096);
        dial.send(Ok(far)).map(|()| BufReader::new(near).lines())
    };
    let serving = serve(UnboundedReceiverStream::new(dialled), policy, clean, || false, stopping.notified());
    let work = async {
        let mut model = Model::default();
        let mut observer = Client::new(connect()?.into_inner().into_inner());
        let mut peers = iter::repeat_with(connect).take(PEERS).collect::<Result<Vec<_>, _>>()?;
        for (id, (who, step, ticks)) in (0..).zip(steps) {
            let ticks = if matches!(step, Step::FailAccept(_)) { ticks + 10 } else { ticks };
            let peer = peers.get_mut(who).ok_or("a drawn peer")?;
            match step {
                Step::Ask(key, call) => {
                    peer.get_mut().write_all(request(id, &key, call).as_bytes()).await?;
                    model.ask(id, who, key, call);
                }
                Step::Cancel => {
                    let cancellation = json!({"jsonrpc": "2.0", "method": "$/cancel", "params": {"id": model.cancel(who)}});
                    peer.get_mut().write_all(format!("{cancellation}\n").as_bytes()).await?;
                }
                Step::Leave => {
                    *peer = connect()?;
                    model.leave(who);
                }
                Step::Settle(is_clean) => assert!(finish(model.settle(is_clean), is_clean), "step {id} finds no such cleanup beside {model:?}"),
                Step::FailAccept(kind) => dial.send(Err(kind.into()))?,
            }
            sleep(Duration::from_millis(TICK * ticks)).await;
            model.pass(TICK * ticks, concurrency.get());
            let mut answered = answers(&mut peers)?;
            answered.sort_unstable();
            model.answers.sort_unstable();
            assert_eq!(answered, model.answers, "answers after step {id} beside {model:?}");
            assert_eq!(observer.status().await?, Status { connections: PEERS + 1, leases: model.leases() }, "leases after step {id} beside {model:?}");
            assert_eq!(cleanups.borrow().keys().cloned().collect::<BTreeSet<_>>(), model.cleaned, "cleanups after step {id} beside {model:?}");
            model.answers.clear();
        }
        let (pause, last) = if shutdown {
            stopping.notify_one();
            assert_matches!(observer.closed().await, LeaseError::Closed, "a shutdown closes live connections before it cleans");
            model.stop();
            (1, model.now)
        } else {
            drop((observer, peers));
            (0..PEERS).for_each(|who| model.leave(who));
            (TICK, u64::MAX)
        };
        while model.uses.values().any(|held| held.cleaning.is_some() || held.is_due(last)) {
            sleep(Duration::from_millis(pause)).await;
            model.pass(pause, concurrency.get());
            while let Some(start) = model.settle(passes) {
                assert!(finish(Some(start), passes), "the end finds no such cleanup beside {model:?}");
            }
        }
        Ok::<_, Box<dyn Error>>(model)
    };
    let (outcome, model) = timeout(Duration::from_hours(1), async { tokio::join!(serving, work) }).await?;
    let model = model?;
    let (stop, rest) = if shutdown { (Stop::Shutdown, 0) } else { (Stop::Idle, IDLE) };
    assert_eq!((outcome.stop, at(), outcome.remaining), (stop, model.now + rest, model.leases()), "the end beside {model:?}");
    assert_eq!(
        (outcome.failed_cleanups.into_keys().collect::<BTreeSet<_>>(), cleanups.into_inner().into_keys().collect::<BTreeSet<_>>()),
        (model.uses.into_iter().filter(|(_, held)| held.owed && held.cleaning.is_none()).map(|(key, _)| key).collect(), model.cleaned),
        "cleanups that failed last and all that started"
    );
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_key_stands_while_somebody_holds_it_and_is_cleaned_once_when_nobody_does(
    #[strategy = steps()] steps: Vec<(usize, Step, u64)>,
    #[strategy = 1_usize..4] concurrency: usize,
    shutdown: bool,
    passes: bool,
) {
    let run = || -> Result<(), Box<dyn Error>> { Builder::new_current_thread().enable_time().start_paused(true).build()?.block_on(follow(steps, NonZero::try_from(concurrency)?, shutdown, passes)) };
    run().map_err(|failure| TestCaseError::fail(failure.to_string()))?;
}

#[tokio::test(start_paused = true)]
async fn a_client_that_asks_for_no_key_keeps_the_next_one_waiting_only_up_to_the_limit() -> Result<(), Box<dyn Error>> {
    let (key, silence) = (LeaseKey::try_new("catalog")?, Duration::from_secs(1));
    let policy = Policy { grace: Duration::ZERO, max_connections: Some(NonZero::<usize>::MIN), connection_timeout: Some(silence), .. };
    let ((silent, first), (holding, second)) = (duplex(4096), duplex(4096));
    let (mut silent, mut holding, mut called, started) = (Client::new(silent), Client::new(holding), None, Instant::now());
    let shutdown = async { called = Some((silent.ping().await, holding.hold(&key, None).await, started.elapsed())) };
    let incoming = stream::iter([Ok(first), Ok(second)]).chain(stream::pending());
    let serving = serve(incoming, policy, async |_: &LeaseKey| Ok::<_, io::Error>(()), || false, shutdown);
    let outcome = timeout(Duration::from_hours(1), serving).await?;
    assert_matches!(called, Some((Ok(()), Ok(()), admitted)) if admitted == silence);
    assert_eq!((outcome.stop, outcome.remaining), (Stop::Shutdown, BTreeMap::from([(key, LeaseState::Held { holders: 1, expires_in_ms: None })])));
    Ok(())
}

#[tokio::test]
async fn a_client_that_never_pauses_delays_no_cleanup() -> Result<(), Box<dyn Error>> {
    const PINGS: u64 = 5_000;
    let (key, cleaned, (mut busy, stream)) = (LeaseKey::try_new("catalog")?, Notify::new(), duplex(1 << 20));
    let pings = (0..PINGS).map(|id| format!("{}\n", json!({"jsonrpc": "2.0", "id": id, "method": "ping"}))).collect::<Vec<_>>().concat();
    let calls = [request(PINGS, &key, Call::Hold(None)), request(PINGS + 1, &key, Call::Release(ReleaseMode::Immediate)), pings].concat();
    busy.write_all(calls.as_bytes()).await?;
    let clean = async |_: &LeaseKey| {
        cleaned.notify_one();
        Ok::<_, io::Error>(())
    };
    let incoming = stream::iter([Ok(stream)]).chain(stream::pending());
    let outcome = serve(incoming, Policy { grace: Duration::ZERO, .. }, clean, || false, cleaned.notified()).await;
    let mut answered = String::new();
    busy.read_to_string(&mut answered).await?;
    assert_eq!((outcome.stop, answered.contains(&(PINGS - 1).to_string())), (Stop::Shutdown, false), "the cleanup waited for the last ping");
    Ok(())
}
