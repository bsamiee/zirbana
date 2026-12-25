use core::cell::RefCell;
use core::error::Error;
use core::future::pending;
use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, iter, mem};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};

use futures::{FutureExt, StreamExt, stream};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::select;
use proptest::{option, property_test};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, duplex};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, pause, sleep, timeout};
use tokio_stream::wrappers::UnboundedReceiverStream;
use zirbana_faults::ran;
use zirbana_leases::server::{Policy, serve};
use zirbana_leases::{Client, LeaseError, LeaseKey, LeaseState, ReleaseMode};

// --- [FIXTURES] ------------------------------------------------------------------------

const TICK: u64 = 100;
const GRACE: u64 = 270;
const PEERS: usize = 3;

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
    let call = prop_oneof![
        6 => option::of(lasts()).prop_map(Call::Hold),
        1 => lasts().prop_map(Call::Renew),
        4 => select(vec![ReleaseMode::Grace, ReleaseMode::Immediate, ReleaseMode::Timed]).prop_map(Call::Release),
    ];
    let step = prop_oneof![
        8 => ("[ab]".prop_filter_map("a key", |text| LeaseKey::try_new(text).ok()), call).prop_map(|(key, call)| Step::Ask(key, call)),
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
    waiting: Vec<(u64, usize, Call)>,
}

impl Use {
    fn hold(&mut self, who: usize, lasts: Option<u64>, now: u64) {
        let standing = self.until.filter(|at| *at > now && (self.timed || lasts.is_some()));
        self.until = standing.max(lasts.map(|lasts| now + lasts));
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
    uses: BTreeMap<LeaseKey, Use>,
    answers: Vec<(u64, Option<i64>)>,
    cleaned: BTreeSet<(u64, LeaseKey)>,
}

impl Model {
    fn ask(&mut self, id: u64, who: usize, key: LeaseKey, call: Call) {
        let now = self.now;
        let held = self.uses.entry(key).or_default();
        let is_limited = (held.timed || !held.holders.is_empty()) && held.until.is_some_and(|at| at > now);
        let is_taken = match call {
            Call::Hold(_) if held.owed => {
                held.until = held.until.or(held.cleaning.is_none().then_some(now));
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
            self.answers.push((id, (!is_taken).then_some(-32602)));
        }
    }

    fn cancel(&mut self, who: usize) -> Option<u64> {
        let mut queues = self.uses.values_mut().map(|held| &mut held.waiting);
        let (id, ..) = queues.find_map(|waiting| waiting.extract_if(.., |(_, waiter, _)| *waiter == who).next())?;
        self.answers.push((id, Some(-32800)));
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
        let mut next = Use { owed: !passes, ..Use::default() };
        for (id, who, call) in self.uses.remove(&start.1)?.waiting {
            self.answers.push((id, (!passes).then_some(-32603)));
            if let (true, Call::Hold(lasts)) = (passes, call) {
                next.hold(who, lasts, self.now);
            }
        }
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
        let standing = self.uses.values_mut().filter(|held| !held.holders.is_empty());
        standing.for_each(|held| held.until = held.until.filter(|at| *at > later));
        self.now = later;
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

fn answers(peers: &mut [Lines<BufReader<DuplexStream>>]) -> Result<Vec<(u64, Option<i64>)>, Box<dyn Error + Send + Sync>> {
    let lines = peers.iter_mut().flat_map(|peer| iter::from_fn(move || peer.next_line().now_or_never()));
    let answers = lines.map(|line| {
        let reply = line?.ok_or("the server closed a live connection")?.parse::<Value>()?;
        Ok((reply.get("id").and_then(Value::as_u64).ok_or("an answer to no request")?, reply.pointer("/error/code").and_then(Value::as_i64)))
    });
    answers.collect()
}

async fn follow(steps: Vec<(usize, Step, u64)>, concurrency: NonZero<usize>) -> Result<(), Box<dyn Error + Send + Sync>> {
    pause();
    sleep(Duration::from_millis(1)).await;
    let (started, cleanups) = (Instant::now(), RefCell::new(BTreeMap::<(u64, LeaseKey), Option<oneshot::Sender<bool>>>::new()));
    let policy = Policy { grace: Duration::from_millis(GRACE), cleanup_concurrency: concurrency, max_pending: const { NonZero::new(64).unwrap() }, .. };
    let clean = async |key: &LeaseKey| {
        let (finish, finished) = oneshot::channel();
        let at = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        cleanups.borrow_mut().insert((at, key.clone()), Some(finish));
        finished.await.unwrap_or_default().ok_or_else(|| io::Error::from(ErrorKind::ResourceBusy))
    };
    let (dial, dialled) = mpsc::unbounded_channel();
    let connect = || {
        let (near, far) = duplex(4096);
        dial.send(Ok(far)).map(|()| BufReader::new(near).lines())
    };
    let serving = serve(UnboundedReceiverStream::new(dialled), policy, clean, async || Ok(()), pending());
    let work = async {
        let mut model = Model::default();
        let mut peers = iter::repeat_with(connect).take(PEERS).collect::<Result<Vec<_>, _>>()?;
        for (id, (who, step, ticks)) in (0..).zip(steps) {
            let peer = peers.get_mut(who).ok_or("a drawn peer")?;
            let ticks = if matches!(step, Step::FailAccept(_)) { ticks + 10 } else { ticks };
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
                Step::Settle(passes) =>
                    if let Some(start) = model.settle(passes) {
                        let finish = cleanups.borrow_mut().get_mut(&start).and_then(Option::take).ok_or("no such cleanup runs")?;
                        finish.send(passes).map_err(|_| "the server gave the cleanup up")?;
                    },
                Step::FailAccept(kind) => dial.send(Err(kind.into()))?,
            }
            sleep(Duration::from_millis(TICK * ticks)).await;
            model.pass(TICK * ticks, concurrency.get());
            let (mut found, mut wanted) = (answers(&mut peers)?, mem::take(&mut model.answers));
            found.sort_unstable();
            wanted.sort_unstable();
            assert_eq!(found, wanted, "answers after step {id} beside {model:?}");
            let begun = cleanups.borrow().keys().cloned().collect::<BTreeSet<_>>();
            assert_eq!(begun, model.cleaned, "cleanups after step {id} beside {model:?}");
        }
        Ok::<_, Box<dyn Error + Send + Sync>>(())
    };
    tokio::select! {
        biased;
        outcome = serving => Err(format!("the server ended: {:?}", outcome.stop).into()),
        followed = work => followed,
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn a_key_stands_while_held_and_is_cleaned_once_when_nobody_does(#[strategy = steps()] steps: Vec<(usize, Step, u64)>, #[strategy = 1_usize..3] limit: usize) {
    ran(follow(steps, NonZero::try_from(limit)?))?;
}

#[tokio::test(start_paused = true)]
async fn a_silent_client_and_a_stuck_cleanup_hold_others_up_only_to_their_limits() -> Result<(), Box<dyn Error>> {
    let (brief, stuck) = (LeaseKey::try_new("brief")?, LeaseKey::try_new("stuck")?);
    let (silence, drain) = (Duration::from_secs(1), Duration::from_secs(5));
    let (max_connections, connection_timeout, shutdown_drain) = (Some(NonZero::<usize>::MIN), Some(silence), Some(drain));
    let policy = Policy { grace: Duration::ZERO, max_connections, connection_timeout, shutdown_drain, clean_on_shutdown: true, .. };
    let ((silent, first), (holding, second)) = (duplex(4096), duplex(4096));
    let (mut silent, mut holding, mut called, started) = (Client::new(silent), Client::new(holding), None, Instant::now());
    let shutdown = async { called = Some((silent.ping().await, holding.hold(&brief, None).await, holding.hold(&stuck, None).await, started.elapsed())) };
    let clean = async |key: &LeaseKey| {
        sleep(if *key == stuck { drain * 2 } else { drain / 2 }).await;
        Ok::<_, io::Error>(())
    };
    let incoming = stream::iter([Ok(first), Ok(second)]).chain(stream::pending());
    let outcome = timeout(Duration::from_hours(1), serve(incoming, policy, clean, async || Ok(()), shutdown)).await?;
    assert_matches!(called, Some((Ok(()), Ok(()), Ok(()), admitted)) if admitted == silence);
    assert_matches!(outcome.stop, Err(LeaseError::Timeout { limit, .. }) if limit == drain);
    assert_eq!((outcome.remaining, started.elapsed()), (BTreeMap::from([(stuck, LeaseState::Cleaning { waiters: 0 })]), silence + drain));
    Ok(())
}
