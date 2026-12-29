use core::{assert_matches, cell::RefCell, error::Error, future::pending, iter, mem, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};

use futures::{FutureExt, StreamExt, stream};
use jsonrpsee_types::ErrorCode;
use proptest::strategy::{Just, Strategy};
use proptest::{arbitrary::any, collection::vec, sample::select};
use proptest::{option, prop_oneof, property_test};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, duplex};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::{Instant, advance, pause, sleep, timeout};
use tokio_stream::wrappers::UnboundedReceiverStream;
use zirbana_faults::ran;
use zirbana_leases::server::{Policy, serve};
use zirbana_leases::{Client, LeaseError, LeaseKey, LeaseState, ReleaseMode};

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [SCENARIOS]

const TICK: u64 = 100;
const GRACE: u64 = 270;
const PEERS: usize = 3;

#[derive(Debug, Clone, Copy)]
enum Operation {
    Hold(Option<u64>),
    Renew(u64),
    Release(ReleaseMode),
}

#[derive(Debug, Clone)]
enum Step {
    Request(LeaseKey, Operation),
    Cancel,
    Disconnect,
    FinishCleanup(bool),
    AcceptError(ErrorKind),
}

fn steps() -> impl Strategy<Value = Vec<(usize, Step, u64)>> {
    let ttl_ms = || select(vec![40_u64, 140, 440]);
    let call = prop_oneof![
        6 => option::of(ttl_ms()).prop_map(Operation::Hold),
        1 => ttl_ms().prop_map(Operation::Renew),
        4 => select(vec![ReleaseMode::Grace, ReleaseMode::Immediate, ReleaseMode::Timed]).prop_map(Operation::Release),
    ];
    let step = prop_oneof![
        8 => ("[ab]".prop_filter_map("a key", |text| LeaseKey::try_new(text).ok()), call).prop_map(|(key, call)| Step::Request(key, call)),
        2 => Just(Step::Cancel),
        2 => Just(Step::Disconnect),
        4 => any::<bool>().prop_map(Step::FinishCleanup),
        1 => select(vec![ErrorKind::NetworkUnreachable, ErrorKind::OutOfMemory]).prop_map(Step::AcceptError),
    ];
    vec((0..PEERS, step, 1_u64..4), 1..40)
}

// --- [MODEL]

#[derive(Debug, Clone, Copy)]
enum Cleanup {
    Queued(u64),
    Running(u64),
    Failed,
}

#[derive(Debug, Default)]
struct LeaseModel {
    holders: BTreeSet<usize>,
    expires_at: Option<u64>,
    grace_until: Option<u64>,
    cleanup: Option<Cleanup>,
    pending: Vec<(u64, usize, Operation)>,
}

impl LeaseModel {
    fn hold(&mut self, connection: usize, ttl_ms: Option<u64>, now: u64) {
        self.expires_at = self.expires_at.max(ttl_ms.map(|ttl_ms| now + ttl_ms));
        self.holders.extend(ttl_ms.is_none().then_some(connection));
    }

    fn release(&mut self, connection: usize, until: u64) -> bool {
        let removed = self.holders.remove(&connection);
        self.grace_until = removed.then_some(until).or(self.grace_until);
        removed
    }

    fn due(&self) -> Option<u64> { self.expires_at.max(self.grace_until).filter(|_| self.holders.is_empty()) }
}

#[derive(Debug, Default)]
struct ServerModel {
    now: u64,
    leases: BTreeMap<LeaseKey, LeaseModel>,
    answers: Vec<(u64, Option<i64>)>,
    cleaned: BTreeSet<(u64, LeaseKey)>,
}

impl ServerModel {
    fn request(&mut self, id: u64, connection: usize, key: LeaseKey, call: Operation) {
        let now = self.now;
        let held = self.leases.entry(key).or_default();
        let is_timed = held.expires_at > Some(now);
        let succeeded = match call {
            Operation::Hold(_) if let Some(state) = held.cleanup => {
                held.cleanup = Some(match state {
                    Cleanup::Failed => Cleanup::Queued(now),
                    Cleanup::Queued(_) | Cleanup::Running(_) => state,
                });
                return held.pending.push((id, connection, call));
            }
            Operation::Hold(ttl_ms) => {
                held.hold(connection, ttl_ms, now);
                true
            }
            Operation::Renew(ttl_ms) => {
                held.expires_at = held.expires_at.max(is_timed.then_some(now + ttl_ms));
                is_timed
            }
            Operation::Release(ReleaseMode::Grace) => held.release(connection, now + GRACE),
            Operation::Release(ReleaseMode::Immediate) => held.release(connection, now),
            Operation::Release(ReleaseMode::Timed) => held.expires_at.take_if(|_| is_timed).is_some(),
        };
        match call {
            Operation::Release(_) if succeeded && held.holders.is_empty() && held.due() <= Some(now) => {
                held.cleanup = Some(Cleanup::Queued(now));
                held.pending.push((id, connection, call));
            }
            _ => self.answers.push((id, (!succeeded).then_some(i64::from(ErrorCode::InvalidParams.code())))),
        }
    }

    fn cancel(&mut self, connection: usize) -> Option<u64> {
        let mut queues = self.leases.values_mut().map(|held| &mut held.pending);
        let (id, ..) = queues.find_map(|pending| pending.extract_if(.., |(_, waiter, _)| *waiter == connection).next())?;
        self.answers.push((id, Some(-32800)));
        Some(id)
    }

    fn disconnect(&mut self, connection: usize) {
        self.leases.values_mut().for_each(|held| {
            held.pending.retain(|(_, waiter, _)| *waiter != connection);
            held.release(connection, self.now + GRACE);
        });
    }

    fn finish_cleanup(&mut self, passes: bool) -> Option<(u64, LeaseKey)> {
        let start = self
            .leases
            .iter()
            .filter_map(|(key, held)| match held.cleanup {
                Some(Cleanup::Running(at)) => Some((at, key.clone())),
                _ => None,
            })
            .min()?;
        let mut next = LeaseModel { cleanup: (!passes).then_some(Cleanup::Failed), ..LeaseModel::default() };
        for (id, connection, call) in self.leases.remove(&start.1)?.pending {
            self.answers.push((id, (!passes).then_some(i64::from(ErrorCode::InternalError.code()))));
            if let (true, Operation::Hold(ttl_ms)) = (passes, call) {
                next.hold(connection, ttl_ms, self.now);
            }
        }
        self.leases.insert(start.1.clone(), next);
        Some(start)
    }

    fn advance(&mut self, time: u64, concurrency: usize) {
        let later = self.now + time;
        let running = self.leases.values().filter(|held| matches!(held.cleanup, Some(Cleanup::Running(_)))).count();
        let queued = self
            .leases
            .iter_mut()
            .filter_map(|(key, held)| {
                held.cleanup = held.cleanup.or_else(|| held.due().filter(|due| *due <= later).map(Cleanup::Queued));
                let Cleanup::Queued(deadline) = held.cleanup? else { return None };
                Some(((deadline, key), held))
            })
            .collect::<BTreeMap<_, _>>();
        self.cleaned.extend(queued.into_iter().take(concurrency - running).map(|((deadline, key), held)| {
            let start = deadline.max(self.now);
            held.cleanup = Some(Cleanup::Running(start));
            (start, key.clone())
        }));
        self.now = later;
    }
}

// --- [PROTOCOL]

fn request(id: u64, key: &LeaseKey, call: Operation) -> String {
    let (method, field, value) = match call {
        Operation::Hold(ttl_ms) => ("hold", "ttl_ms", json!(ttl_ms)),
        Operation::Renew(ttl_ms) => ("renew", "ttl_ms", json!(ttl_ms)),
        Operation::Release(mode) => ("release", "mode", json!(mode)),
    };
    format!("{}\n", json!({"jsonrpc": "2.0", "id": id, "method": method, "params": {"key": key, field: value}}))
}

fn answers(peers: &mut [Lines<BufReader<DuplexStream>>]) -> Result<Vec<(u64, Option<i64>)>, Box<dyn Error + Send + Sync>> {
    peers
        .iter_mut()
        .flat_map(|peer| iter::from_fn(move || peer.next_line().now_or_never()))
        .map(|line| {
            let reply = line?.ok_or("the server closed a live connection")?.parse::<Value>()?;
            Ok((reply.get("id").and_then(Value::as_u64).ok_or("an answer to no request")?, reply.pointer("/error/code").and_then(Value::as_i64)))
        })
        .collect()
}

async fn run_scenario(steps: Vec<(usize, Step, u64)>, concurrency: NonZero<usize>) -> Result<(), Box<dyn Error + Send + Sync>> {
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
    let (accept, incoming) = mpsc::unbounded_channel();
    let connect = || {
        let (near, far) = duplex(4096);
        accept.send(Ok(far)).map(|()| BufReader::new(near).lines())
    };
    let serving = serve(UnboundedReceiverStream::new(incoming), policy, clean, || false, pending());
    let work = async {
        let mut model = ServerModel::default();
        let mut peers = iter::repeat_with(connect).take(PEERS).collect::<Result<Vec<_>, _>>()?;
        for (id, (connection, step, ticks)) in (0..).zip(steps) {
            let peer = peers.get_mut(connection).ok_or("a drawn peer")?;
            let ticks = if matches!(step, Step::AcceptError(_)) { ticks + 10 } else { ticks };
            match step {
                Step::Request(key, call) => {
                    peer.get_mut().write_all(request(id, &key, call).as_bytes()).await?;
                    model.request(id, connection, key, call);
                }
                Step::Cancel => {
                    let cancellation = json!({"jsonrpc": "2.0", "method": "$/cancel", "params": {"id": model.cancel(connection)}});
                    peer.get_mut().write_all(format!("{cancellation}\n").as_bytes()).await?;
                }
                Step::Disconnect => {
                    *peer = connect()?;
                    model.disconnect(connection);
                }
                Step::FinishCleanup(passes) =>
                    if let Some(start) = model.finish_cleanup(passes) {
                        let finish = cleanups.borrow_mut().get_mut(&start).and_then(Option::take).ok_or("no such cleanup runs")?;
                        finish.send(passes).map_err(|_| "the server gave the cleanup up")?;
                    },
                Step::AcceptError(kind) => accept.send(Err(kind.into()))?,
            }
            sleep(Duration::from_millis(TICK * ticks)).await;
            model.advance(TICK * ticks, concurrency.get());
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
fn shared_lease_replies_and_cleanups_follow_holders_and_deadlines(#[strategy = steps()] steps: Vec<(usize, Step, u64)>, #[strategy = 1_usize..3] limit: usize) {
    ran(run_scenario(steps, NonZero::try_from(limit)?))?;
}

#[tokio::test]
async fn returning_a_timed_hold_preserves_another_holders_grace() -> Result<(), Box<dyn Error + Send + Sync>> {
    let key = LeaseKey::try_new("checkout")?;
    let ask = |connection, operation| (connection, Step::Request(key.clone(), operation), 1);
    let steps = vec![ask(0, Operation::Hold(Some(GRACE * 2))), ask(1, Operation::Hold(None)), (1, Step::Disconnect, 1), ask(0, Operation::Release(ReleaseMode::Timed)), ask(1, Operation::Hold(None))];
    run_scenario(steps, NonZero::<usize>::MIN).await
}

#[tokio::test(start_paused = true)]
async fn a_hold_after_grace_waits_for_queued_cleanup() -> Result<(), Box<dyn Error>> {
    let [busy, checkout] = [LeaseKey::try_new("busy")?, LeaseKey::try_new("checkout")?];
    let (started, resume) = (Notify::new(), Notify::new());
    let policy = Policy { grace: Duration::from_millis(GRACE), .. };
    let (near, far) = duplex(4096);
    let clean = async |key: &LeaseKey| {
        (*key == busy).ok_or_else(|| io::Error::from(ErrorKind::ResourceBusy))?;
        started.notify_one();
        resume.notified().await;
        Ok::<_, io::Error>(())
    };
    let serving = serve(stream::iter([Ok(far)]), policy, clean, || false, pending());
    let work = async {
        let mut client = Client::new(near);
        client.hold(&busy, None).await?;
        client.release(&busy, ReleaseMode::Grace).await?;
        started.notified().await;
        client.hold(&checkout, None).await?;
        client.release(&checkout, ReleaseMode::Grace).await?;
        advance(policy.grace).await;
        let mut hold = core::pin::pin!(client.hold(&checkout, None));
        assert_matches!(timeout(policy.grace, &mut hold).await, Err(_), "the cleanup of {busy} still occupies the only slot");
        resume.notify_one();
        assert_matches!(hold.await, Err(LeaseError::Refused(refusal)) if refusal.code == ErrorCode::InternalError.code());
        Ok::<_, LeaseError>(())
    };
    let (outcome, called) = tokio::join!(serving, work);
    called?;
    outcome.stop?;
    assert_eq!(outcome.failed_cleanups.get(&checkout).map(io::Error::kind), Some(ErrorKind::ResourceBusy));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn connection_and_shutdown_timeouts_bound_stalled_work() -> Result<(), Box<dyn Error>> {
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
    let outcome = timeout(Duration::from_hours(1), serve(incoming, policy, clean, || false, shutdown)).await?;
    assert_matches!(called, Some((Ok(()), Ok(()), Ok(()), admitted)) if admitted == silence);
    assert_matches!(outcome.stop, Err(LeaseError::Timeout { limit, .. }) if limit == drain);
    assert_eq!((outcome.remaining, started.elapsed()), (BTreeMap::from([(stuck, LeaseState::Cleaning { waiters: 0 })]), silence + drain));
    Ok(())
}
