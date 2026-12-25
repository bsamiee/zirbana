use core::cell::RefCell;
use core::error::Error;
use core::future::pending;
use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, mem};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::iter;

use futures::{FutureExt, StreamExt, stream};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::select;
use proptest::{option, property_test};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, duplex};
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
const FOREVER: u64 = u64::MAX;

// --- [STEPS]

#[derive(Debug, Clone, Copy)]
enum Call {
    Hold(Option<u64>),
    Renew(u64),
    Release(ReleaseMode),
}

#[derive(Debug, Clone)]
enum Step {
    Ask(usize, LeaseKey, Call),
    Leave(usize, Option<LeaseKey>),
    Settle(bool),
}

#[derive(Debug, Clone, Copy)]
enum Ending {
    Idle,
    Shutdown { cleans: bool },
}

fn steps() -> impl Strategy<Value = Vec<(Step, u64)>> {
    let key = || "[abc]".prop_filter_map("a key", |text| LeaseKey::try_new(text).ok());
    let lasts = || select(vec![40_u64, 140, 440]);
    let release = select(vec![ReleaseMode::Grace, ReleaseMode::Immediate, ReleaseMode::Timed]);
    let call = prop_oneof![6 => option::weighted(0.3, lasts()).prop_map(Call::Hold), 1 => lasts().prop_map(Call::Renew), 4 => release.prop_map(Call::Release)];
    let step = prop_oneof![
        8 => (0..PEERS, key(), call).prop_map(|(who, key, call)| Step::Ask(who, key, call)),
        2 => (0..PEERS, option::of(key())).prop_map(|(who, asked)| Step::Leave(who, asked)),
        4 => any::<bool>().prop_map(Step::Settle),
    ];
    vec((step, 1_u64..4), 1..40)
}

// --- [MODEL]

#[derive(Debug, Default)]
struct Use {
    claims: BTreeMap<Option<usize>, (u64, u64)>,
    waiting: Vec<(Option<u64>, usize, Call)>,
    cleaning: Option<u64>,
    failures: u32,
}

impl Use {
    fn last(&self) -> (u64, u64) { self.claims.values().copied().max().unwrap_or((0, FOREVER)) }

    fn claim(&mut self, who: usize, lasts: Option<u64>, now: u64) {
        let (holder, until) = lasts.map_or((Some(who), FOREVER), |lasts| (None, now + lasts));
        let held = self.claims.entry(holder).or_default();
        *held = (*held).max((until, until));
    }

    fn end(&mut self, holder: Option<usize>, now: u64, due: u64) -> bool { self.claims.get_mut(&holder).filter(|claim| claim.0 > now).map(|claim| *claim = (now, due)).is_some() }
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
    fn ask(&mut self, id: u64, who: usize, key: &LeaseKey, call: Call) {
        let now = self.now;
        let held = self.uses.entry(key.clone()).or_default();
        let answer = match call {
            Call::Hold(_) if held.cleaning.is_some() || held.failures > 0 || !held.waiting.is_empty() => {
                if held.cleaning.is_none() && held.last().1 > now {
                    held.claims = BTreeMap::from([(None, (now, now))]);
                }
                None
            }
            Call::Hold(lasts) => {
                held.claim(who, lasts, now);
                Some(Ok(()))
            }
            Call::Renew(lasts) if held.claims.get(&None).is_some_and(|claim| claim.0 > now) => {
                held.claim(who, Some(lasts), now);
                Some(Ok(()))
            }
            Call::Release(mode) if held.end((mode != ReleaseMode::Timed).then_some(who), now, if mode == ReleaseMode::Grace { now + GRACE } else { now }) =>
                (held.last().0 > now || mode == ReleaseMode::Grace).then_some(Ok(())),
            Call::Renew(_) | Call::Release(_) => Some(Err(-32602)),
        };
        match answer {
            Some(answer) => self.answers.push((id, answer)),
            None => held.waiting.push((Some(id), who, call)),
        }
    }

    fn leave(&mut self, who: usize) {
        let now = self.now;
        self.answers.clear();
        self.uses.values_mut().for_each(|held| {
            held.waiting.retain(|(_, waiter, call)| *waiter != who || matches!(call, Call::Release(_)));
            held.waiting.iter_mut().filter(|(_, waiter, _)| *waiter == who).for_each(|(id, ..)| *id = None);
            held.end(Some(who), now, now + GRACE);
        });
    }

    fn settle(&mut self, passes: bool) -> Option<(u64, LeaseKey)> {
        let (now, (started, key)) = (self.now, self.uses.iter().filter_map(|(key, held)| Some((held.cleaning?, key.clone()))).min()?);
        let Use { waiting, failures, .. } = self.uses.remove(&key)?;
        let answer = if passes { Ok(()) } else { Err(-32603) };
        self.answers.extend(waiting.iter().filter_map(|(id, ..)| Some(((*id)?, answer))));
        let mut next = Use { failures: if passes { 0 } else { failures + 1 }, ..Use::default() };
        if passes {
            waiting.into_iter().for_each(|(_, who, call)| {
                if let Call::Hold(lasts) = call {
                    next.claim(who, lasts, now);
                }
            });
        } else {
            self.failed.insert(key.clone());
            next.claims.extend((failures < self.retries).then(|| (None, (now, now + (DELAY << failures)))));
        }
        if !passes || !next.claims.is_empty() {
            self.uses.insert(key.clone(), next);
        }
        Some((started, key))
    }

    fn pass(&mut self, time: u64, concurrency: usize) {
        let later = self.now + time;
        while self.uses.values().filter(|held| held.cleaning.is_some()).count() < concurrency
            && let Some((due, key)) = self.uses.iter().map(|(key, held)| (held.last().1, key.clone())).min()
            && due <= later
            && let Some(held) = self.uses.get_mut(&key)
        {
            let start = due.max(self.now);
            held.claims.clear();
            held.cleaning = Some(start);
            self.cleaned.insert((start, key));
        }
        self.uses.retain(|_, held| held.cleaning.is_some() || held.failures > 0 || !held.claims.is_empty());
        self.now = later;
    }

    fn stop(&mut self, cleans: bool) {
        let now = self.now;
        self.retries = 0;
        self.uses.values_mut().for_each(|held| {
            held.waiting.clear();
            match (held.cleaning, held.last().1 > now) {
                (None, true) if cleans => held.claims = BTreeMap::from([(None, (now, now))]),
                (None, true) if held.failures > 0 => held.claims.clear(),
                _ => (),
            }
        });
    }

    fn is_busy(&self, until: u64) -> bool { self.uses.values().any(|held| held.cleaning.is_some() || held.last().1 <= until) }

    fn leases(&self) -> BTreeMap<LeaseKey, LeaseState> {
        let left = |at: u64| (at != FOREVER).then(|| at.saturating_sub(self.now));
        let states = self.uses.iter().map(|(key, held)| {
            let ((end, due), waiters) = (held.last(), held.waiting.iter().filter(|(.., call)| matches!(call, Call::Hold(_))).count());
            let state = match held.cleaning {
                Some(_) => LeaseState::Cleaning { waiters },
                None if due <= self.now => LeaseState::Queued { waiters },
                None if held.failures > 0 => LeaseState::Failed { attempts: held.failures, retry_in_ms: left(due), reason: REASON.to_owned() },
                None if end > self.now => LeaseState::Held {
                    holders: held.claims.values().filter(|claim| claim.0 == FOREVER).count(),
                    expires_in_ms: held.claims.get(&None).filter(|claim| claim.0 > self.now).and_then(|claim| left(claim.0)),
                },
                None => LeaseState::Grace { expires_in_ms: left(due) },
            };
            (key.clone(), state)
        });
        states.collect()
    }
}

// --- [WIRE]

async fn ask(peer: &mut Lines<BufReader<DuplexStream>>, id: u64, key: &LeaseKey, call: Call) -> io::Result<()> {
    let (method, params) = match call {
        Call::Hold(lasts) => ("hold", json!({"key": key, "ttl_ms": lasts})),
        Call::Renew(lasts) => ("renew", json!({"key": key, "ttl_ms": lasts})),
        Call::Release(mode) => ("release", json!({"key": key, "mode": mode})),
    };
    let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    peer.get_mut().write_all(format!("{request}\n").as_bytes()).await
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

async fn follow(steps: Vec<(Step, u64)>, concurrency: NonZero<usize>, ending: Ending, passes: bool) -> Result<(), Box<dyn Error>> {
    let (started, stopping, cleanups) = (Instant::now(), Notify::new(), RefCell::new(BTreeMap::<(u64, LeaseKey), Option<oneshot::Sender<bool>>>::new()));
    let at = || u64::try_from(started.elapsed().as_millis()).unwrap_or(FOREVER);
    let policy = Policy {
        grace: Duration::from_millis(GRACE),
        idle: Some(Duration::from_millis(IDLE)),
        cleanup_concurrency: concurrency,
        max_pending: const { NonZero::new(64).unwrap() },
        cleanup_retries: RETRIES,
        retry_delay: Duration::from_millis(DELAY),
        clean_on_shutdown: matches!(ending, Ending::Shutdown { cleans: true }),
        ..
    };
    let clean = async |key: &LeaseKey| {
        let (finish, finished) = oneshot::channel();
        cleanups.borrow_mut().insert((at(), key.clone()), Some(finish));
        finished.await.unwrap_or_default().then_some(()).ok_or_else(|| io::Error::other(REASON))
    };
    let settle = |start: &(u64, LeaseKey), is_clean: bool| cleanups.borrow_mut().get_mut(start).and_then(Option::take).is_some_and(|finish| finish.send(is_clean).is_ok());
    let (dial, dialled) = mpsc::unbounded_channel();
    let connect = || {
        let (near, far) = duplex(4096);
        dial.send(far).map(|()| BufReader::new(near).lines())
    };
    let serving = serve(UnboundedReceiverStream::new(dialled).map(Ok), policy, clean, async || Ok(()), stopping.notified());

    let work = async {
        let mut model = Model { retries: RETRIES, ..Model::default() };
        let mut observer = Client::new(connect()?.into_inner().into_inner());
        let mut peers = iter::repeat_with(connect).take(PEERS).collect::<Result<Vec<_>, _>>()?;
        for (id, (step, ticks)) in (0..).zip(steps) {
            match step {
                Step::Ask(who, key, call) => {
                    ask(peers.get_mut(who).ok_or("a drawn peer")?, id, &key, call).await?;
                    model.ask(id, who, &key, call);
                }
                Step::Leave(who, asked) => {
                    let mut leaving = mem::replace(peers.get_mut(who).ok_or("a drawn peer")?, connect()?);
                    if let Some(key) = asked {
                        ask(&mut leaving, id, &key, Call::Hold(None)).await?;
                        model.ask(id, who, &key, Call::Hold(None));
                    }
                    model.leave(who);
                }
                Step::Settle(is_clean) => {
                    let is_settled = model.settle(is_clean).is_none_or(|start| settle(&start, is_clean));
                    assert!(is_settled, "step {id} found no such cleanup beside {model:?}");
                }
            }
            sleep(Duration::from_millis(TICK * ticks)).await;
            model.pass(TICK * ticks, concurrency.get());
            let (mut answered, mut expected) = (answers(&mut peers)?, mem::take(&mut model.answers));
            answered.sort_unstable();
            expected.sort_unstable();
            assert_eq!(answered, expected, "answers after step {id} beside {model:?}");
            assert_eq!(cleanups.borrow().keys().cloned().collect::<BTreeSet<_>>(), model.cleaned, "cleanups after step {id} beside {model:?}");
            assert_eq!(observer.status().await?, Status { connections: PEERS + 1, leases: model.leases() }, "leases after step {id} beside {model:?}");
        }
        let (pause, until) = match ending {
            Ending::Idle => {
                drop((observer, peers));
                (0..PEERS).for_each(|who| model.leave(who));
                (TICK, FOREVER - 1)
            }
            Ending::Shutdown { cleans } => {
                stopping.notify_one();
                assert_matches!(observer.closed().await, LeaseError::Closed, "a shutdown closes live connections before it cleans");
                model.stop(cleans);
                (1, model.now)
            }
        };
        while model.is_busy(until) {
            sleep(Duration::from_millis(pause)).await;
            model.pass(pause, concurrency.get());
            while let Some(start) = model.settle(passes) {
                assert!(settle(&start, passes), "the ending found no such cleanup beside {model:?}");
            }
        }
        Ok::<_, Box<dyn Error>>(model)
    };
    let (outcome, model) = timeout(Duration::from_hours(1), async { tokio::try_join!(serving.map(Ok), work) }).await??;
    let (stop, rest) = match ending {
        Ending::Idle => (Stop::Idle, IDLE),
        Ending::Shutdown { .. } => (Stop::Shutdown, 0),
    };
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
    #[strategy = steps()] steps: Vec<(Step, u64)>,
    #[strategy = 1_usize..4] concurrency: usize,
    #[strategy = select(vec![Ending::Idle, Ending::Shutdown { cleans: false }, Ending::Shutdown { cleans: true }])] ending: Ending,
    passes: bool,
) {
    let run = || -> Result<(), Box<dyn Error>> { Builder::new_current_thread().enable_time().start_paused(true).build()?.block_on(follow(steps, NonZero::try_from(concurrency)?, ending, passes)) };
    run().map_err(|failure| TestCaseError::fail(failure.to_string()))?;
}

#[tokio::test(start_paused = true)]
async fn a_connection_that_holds_nothing_gives_its_place_to_the_next() -> Result<(), Box<dyn Error>> {
    let (key, wait) = (LeaseKey::try_new("catalog")?, Duration::from_secs(1));
    let ((silent, first), (holding, second)) = (duplex(4096), duplex(4096));
    let policy = Policy { grace: Duration::ZERO, max_connections: Some(NonZero::<usize>::MIN), connection_timeout: Some(wait), .. };
    let incoming = stream::iter([Err(ErrorKind::ConnectionAborted.into()), Ok(first), Ok(second)]);
    let serving = serve(incoming, policy, async |_: &LeaseKey| Ok::<_, io::Error>(()), async || Ok(()), pending());
    let calling = async move {
        let (mut silent, mut holding) = (Client::new(silent), Client::new(holding));
        silent.ping().await?;
        let connected = Instant::now();
        holding.hold(&key, None).await?;
        assert_eq!(connected.elapsed(), wait);
        assert_matches!(silent.closed().await, LeaseError::Closed);
        sleep(wait * 2).await;
        holding.ping().await
    };
    let (outcome, called) = timeout(Duration::from_hours(1), async { tokio::join!(serving, calling) }).await?;
    called?;
    assert_eq!((outcome.stop?, outcome.remaining), (Stop::Closed, BTreeMap::new()));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_cleanup_that_hangs_keeps_its_caller_and_a_shutdown_only_up_to_their_limits() -> Result<(), Box<dyn Error>> {
    let (key, limit, drain) = (LeaseKey::try_new("catalog")?, Duration::from_mins(1), Duration::from_secs(5));
    let policy = Policy { grace: Duration::ZERO, cleanup_timeout: Some(limit), shutdown_drain: Some(drain), clean_on_shutdown: true, .. };
    let (near, far) = duplex(4096);
    let (mut client, mut called, started) = (Client::new(near), None, Instant::now());
    let shutdown = async { called = Some((client.hold(&key, None).await, client.release(&key, ReleaseMode::Immediate).await, started.elapsed())) };
    let incoming = stream::iter([Ok(far)]).chain(stream::pending());
    let serving = serve(incoming, policy, async |_: &LeaseKey| pending::<io::Result<()>>().await, async || Ok(()), shutdown);
    let outcome = timeout(Duration::from_hours(1), serving).await?;
    assert_matches!(called, Some((Ok(()), Err(LeaseError::Refused(refusal)), waited)) if refusal.code == -32603 && waited == limit);
    assert_matches!(outcome.stop, Err(LeaseError::Timeout { limit: within, .. }) if within == drain);
    assert_eq!((outcome.remaining, started.elapsed()), (BTreeMap::from([(key, LeaseState::Cleaning { waiters: 0 })]), limit + drain));
    Ok(())
}
