use core::assert_matches;
use core::cell::RefCell;
use core::error::Error;
use core::future::pending;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::iter;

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
const DELAY: u64 = 30;
const RETRIES: u32 = 2;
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
    until: Option<u64>,
    timed: bool,
    owed: bool,
    cleaning: Option<u64>,
    failures: u32,
    waiting: Vec<(u64, usize, Call)>,
}

impl Use {
    fn hold(&mut self, who: usize, lasts: Option<u64>, now: u64) {
        self.until = self.until.filter(|at| *at > now && (self.timed || lasts.is_some())).max(lasts.map(|lasts| now + lasts));
        self.timed = self.until.is_some();
        self.holders.extend(lasts.is_none().then_some(who));
    }

    fn leave(&mut self, who: usize, now: u64) -> bool {
        let is_left = self.holders.remove(&who);
        if is_left && self.holders.is_empty() {
            (self.timed, self.until) = (self.until.is_some(), self.until.max(Some(now + GRACE)));
        }
        is_left
    }

    fn is_due(&self, at: u64) -> bool { self.holders.is_empty() && self.until.is_some_and(|until| until <= at) }
}

#[derive(Debug, Default)]
struct Model {
    now: u64,
    retries: u32,
    uses: BTreeMap<LeaseKey, Use>,
    answers: Vec<(u64, Result<(), i64>)>,
    cleaned: BTreeSet<(u64, LeaseKey)>,
    failed: BTreeSet<LeaseKey>,
}

impl Model {
    fn ask(&mut self, id: u64, who: usize, key: LeaseKey, call: Call) {
        let now = self.now;
        let held = self.uses.entry(key).or_default();
        let is_limited = (held.timed || !held.holders.is_empty()) && held.until.is_some_and(|at| at > now);
        let is_taken = match call {
            Call::Hold(_) if held.owed => {
                held.until = held.until.filter(|at| *at <= now).or(held.cleaning.is_none().then_some(now));
                return held.waiting.push((id, who, call));
            }
            Call::Hold(lasts) => {
                held.hold(who, lasts, now);
                true
            }
            Call::Renew(lasts) => {
                held.until = held.until.max(is_limited.then_some(now + lasts));
                is_limited
            }
            Call::Release(ReleaseMode::Grace) => held.leave(who, now),
            Call::Release(ReleaseMode::Immediate) => held.holders.remove(&who),
            Call::Release(ReleaseMode::Timed) => {
                held.until = held.until.filter(|_| !is_limited);
                is_limited
            }
        };
        if is_taken && held.holders.is_empty() && held.until.is_none() {
            (held.owed, held.timed, held.until) = (true, false, Some(now));
            held.waiting.push((id, who, call));
        } else {
            self.answers.push((id, is_taken.ok_or(-32602)));
        }
    }

    fn cancel(&mut self, who: usize) -> Option<u64> {
        let id = self.uses.values_mut().find_map(|held| {
            let at = held.waiting.iter().position(|(_, waiter, _)| *waiter == who)?;
            Some(held.waiting.remove(at).0)
        })?;
        self.answers.push((id, Err(-32800)));
        Some(id)
    }

    fn leave(&mut self, who: usize) {
        self.uses.values_mut().for_each(|held| {
            held.waiting.retain(|(_, waiter, _)| *waiter != who);
            held.leave(who, self.now);
        });
    }

    fn settle(&mut self, passes: bool) -> Option<(u64, LeaseKey)> {
        let start = self.uses.iter().filter_map(|(key, held)| Some((held.cleaning?, key.clone()))).min()?;
        let Use { waiting, failures, .. } = self.uses.remove(&start.1)?;
        let mut next = Use { owed: !passes, failures: failures + 1, until: (failures < self.retries).then(|| self.now + (DELAY << failures)), ..Use::default() };
        if passes {
            next = Use::default();
            waiting.iter().filter_map(|&(_, who, call)| if let Call::Hold(lasts) = call { Some((who, lasts)) } else { None }).for_each(|(who, lasts)| next.hold(who, lasts, self.now));
        } else {
            self.failed.insert(start.1.clone());
        }
        self.answers.extend(waiting.into_iter().map(|(id, ..)| (id, passes.ok_or(-32603))));
        self.uses.insert(start.1.clone(), next);
        Some(start)
    }

    fn pass(&mut self, time: u64, concurrency: usize) {
        let later = self.now + time;
        while self.uses.values().filter(|held| held.cleaning.is_some()).count() < concurrency
            && let Some((key, held)) = self.uses.iter_mut().filter(|(_, held)| held.is_due(later)).min_by_key(|(_, held)| held.until)
        {
            let start = held.until.take().max(Some(self.now));
            (held.owed, held.timed, held.cleaning) = (true, false, start);
            self.cleaned.extend(start.map(|at| (at, key.clone())));
        }
        self.uses.values_mut().filter(|held| !held.holders.is_empty()).for_each(|held| held.until = held.until.filter(|at| *at > later));
        self.now = later;
    }

    fn stop(&mut self, cleans: bool) {
        let (now, standing) = (self.now, self.leases());
        self.retries = 0;
        self.uses.retain(|key, _| standing.contains_key(key));
        self.uses.values_mut().for_each(|held| held.waiting.clear());
        self.uses.values_mut().filter(|held| held.cleaning.is_none() && !held.is_due(now) && (cleans || held.owed)).for_each(|held| {
            held.holders.clear();
            (held.timed, held.until) = (false, cleans.then_some(now));
        });
    }

    fn leases(&self) -> BTreeMap<LeaseKey, LeaseState> {
        let states = self.uses.iter().filter_map(|(key, held)| {
            let left = held.until.map(|at| at.saturating_sub(self.now));
            let waiters = held.waiting.iter().filter(|(.., call)| matches!(call, Call::Hold(_))).count();
            let state = match held.cleaning {
                Some(_) => LeaseState::Cleaning { waiters },
                None if held.is_due(self.now) => LeaseState::Queued { waiters },
                None if held.owed => LeaseState::Failed { attempts: held.failures, retry_in_ms: left, reason: REASON.to_owned() },
                None if held.timed || !held.holders.is_empty() => LeaseState::Held { holders: held.holders.len(), expires_in_ms: left },
                None => LeaseState::Grace { expires_in_ms: Some(left?) },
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
        let reply = serde_json::from_str::<Value>(&line?.ok_or("the server closed a live connection")?)?;
        let id = reply.get("id").and_then(Value::as_u64).ok_or("an answer to no request")?;
        Ok((id, reply.pointer("/error/code").and_then(Value::as_i64).map_or(Ok(()), Err)))
    });
    answers.collect()
}

async fn follow(steps: Vec<(usize, Step, u64)>, concurrency: NonZero<usize>, shutdown: Option<bool>, passes: bool) -> Result<(), Box<dyn Error>> {
    let (started, stopping, cleanups) = (Instant::now(), Notify::new(), RefCell::new(BTreeMap::<(u64, LeaseKey), Option<oneshot::Sender<bool>>>::new()));
    let at = || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let policy = Policy {
        grace: Duration::from_millis(GRACE),
        idle: Some(Duration::from_millis(IDLE)),
        cleanup_concurrency: concurrency,
        max_pending: const { NonZero::new(64).unwrap() },
        cleanup_retries: RETRIES,
        retry_delay: Duration::from_millis(DELAY),
        clean_on_shutdown: shutdown == Some(true),
        ..
    };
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
    let serving = serve(UnboundedReceiverStream::new(dialled), policy, clean, async || Ok(()), stopping.notified());
    let work = async {
        let mut model = Model { retries: RETRIES, ..Model::default() };
        let mut observer = Client::new(connect()?.into_inner().into_inner());
        let mut peers = iter::repeat_with(connect).take(PEERS).collect::<Result<Vec<_>, _>>()?;
        for (id, (who, step, ticks)) in (0..).zip(steps) {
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
        let (pause, last) = if let Some(cleans) = shutdown {
            stopping.notify_one();
            assert_matches!(observer.closed().await, LeaseError::Closed, "a shutdown closes live connections before it cleans");
            model.stop(cleans);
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
    let (outcome, model) = timeout(Duration::from_hours(1), async { tokio::try_join!(serving.map(Ok), work) }).await??;
    let (stop, rest) = if shutdown.is_some() { (Stop::Shutdown, 0) } else { (Stop::Idle, IDLE) };
    assert_eq!((outcome.stop?, at(), outcome.remaining), (stop, model.now + rest, model.leases()), "the end beside {model:?}");
    assert_eq!(
        (outcome.failed_cleanups.into_keys().collect::<BTreeSet<_>>(), cleanups.into_inner().into_keys().collect::<BTreeSet<_>>()),
        (model.failed, model.cleaned),
        "failed and started cleanups"
    );
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_key_stands_while_somebody_holds_it_and_is_cleaned_once_when_nobody_does(
    #[strategy = steps()] steps: Vec<(usize, Step, u64)>,
    #[strategy = 1_usize..4] concurrency: usize,
    shutdown: Option<bool>,
    passes: bool,
) {
    let run = || -> Result<(), Box<dyn Error>> { Builder::new_current_thread().enable_time().start_paused(true).build()?.block_on(follow(steps, NonZero::try_from(concurrency)?, shutdown, passes)) };
    run().map_err(|failure| TestCaseError::fail(failure.to_string()))?;
}

#[tokio::test(start_paused = true)]
async fn a_client_a_cleanup_and_a_shutdown_that_hang_keep_others_only_up_to_their_limits() -> Result<(), Box<dyn Error>> {
    let (key, [silence, limit, drain]) = (LeaseKey::try_new("catalog")?, [1, 60, 5].map(Duration::from_secs));
    let policy = Policy {
        grace: Duration::ZERO,
        max_connections: Some(NonZero::<usize>::MIN),
        connection_timeout: Some(silence),
        cleanup_timeout: Some(limit),
        shutdown_drain: Some(drain),
        clean_on_shutdown: true,
        ..
    };
    let ((silent, first), (holding, second)) = (duplex(4096), duplex(4096));
    let (mut silent, mut holding, mut called, started) = (Client::new(silent), Client::new(holding), None, Instant::now());
    let shutdown = async { called = Some((silent.ping().await, holding.hold(&key, None).await, started.elapsed(), holding.release(&key, ReleaseMode::Immediate).await, started.elapsed())) };
    let incoming = stream::iter([Ok(first), Ok(second)]).chain(stream::pending());
    let serving = serve(incoming, policy, async |_: &LeaseKey| pending::<io::Result<()>>().await, async || Ok(()), shutdown);
    let outcome = timeout(Duration::from_hours(1), serving).await?;
    assert_matches!(called, Some((Ok(()), Ok(()), admitted, Err(LeaseError::Refused(refusal)), refused)) if (admitted, refusal.code, refused) == (silence, -32603, silence + limit));
    assert_matches!(outcome.stop, Err(LeaseError::Timeout { limit: within, .. }) if within == drain);
    assert_eq!((outcome.remaining, started.elapsed()), (BTreeMap::from([(key, LeaseState::Cleaning { waiters: 0 })]), silence + limit + drain));
    Ok(())
}

#[tokio::test]
async fn a_client_that_never_pauses_delays_no_cleanup() -> Result<(), Box<dyn Error>> {
    const PINGS: u64 = 5_000;
    let (key, cleaned, (mut busy, stream)) = (LeaseKey::try_new("catalog")?, Notify::new(), duplex(1 << 20));
    let pings = (0..PINGS).map(|id| format!("{}\n", json!({"jsonrpc": "2.0", "id": id, "method": "ping"}))).collect::<String>();
    let calls = [request(PINGS, &key, Call::Hold(None)), request(PINGS + 1, &key, Call::Release(ReleaseMode::Immediate)), pings].concat();
    busy.write_all(calls.as_bytes()).await?;
    let clean = async |_: &LeaseKey| {
        cleaned.notify_one();
        Ok::<_, io::Error>(())
    };
    let incoming = stream::iter([Ok(stream)]).chain(stream::pending());
    let outcome = serve(incoming, Policy { grace: Duration::ZERO, .. }, clean, async || Ok(()), cleaned.notified()).await;
    let mut answered = String::new();
    busy.read_to_string(&mut answered).await?;
    assert_eq!((outcome.stop?, answered.contains(&(PINGS - 1).to_string())), (Stop::Shutdown, false), "the cleanup waited for the last ping");
    Ok(())
}
