use core::future::{pending, ready};
use core::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use futures::future::{FutureExt, OptionFuture};
use futures::stream::{self, StreamExt, TryStreamExt};
use tokio::sync::{Notify, RwLock, RwLockReadGuard};
use tokio::task::yield_now;
use tokio_util::sync::CancellationToken;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [FAULTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Fault {
    LostRequest,
    LostReply,
    Unreachable,
    CrashBefore,
    CrashAfter,
    Cancellation,
}

impl Fault {
    pub fn at(self, call: usize) -> Arc<Failpoint> { Failpoint::new(Action::Fault { fault: self, at: call }) }

    const fn is_crash(self) -> bool { matches!(self, Self::CrashBefore | Self::CrashAfter) }
}

#[derive(Debug, Clone, Copy, derive_more::Display)]
enum Side {
    #[display("before")]
    Before,
    #[display("after")]
    After,
}

#[derive(Debug, Clone, Copy, derive_more::Display)]
enum Action {
    #[display("no fault")]
    Off,
    #[display("{fault} at call {at}")]
    Fault { fault: Fault, at: usize },
    #[display("a pause {side} call {at}")]
    Pause { side: Side, at: usize },
}

#[derive(Debug, derive_more::Display)]
#[display("{action}")]
pub struct Failpoint {
    action: Action,
    calls: AtomicUsize,
    under_way: RwLock<()>,
    reached: CancellationToken,
    released: CancellationToken,
    pub(super) silenced: Notify,
}

impl Failpoint {
    fn new(action: Action) -> Arc<Self> {
        Arc::new(Self { action, calls: AtomicUsize::new(0), under_way: RwLock::new(()), reached: CancellationToken::new(), released: CancellationToken::new(), silenced: Notify::new() })
    }

    pub fn off() -> Arc<Self> { Self::new(Action::Off) }

    // --- [OBSERVATIONS]

    pub fn calls(&self) -> usize { self.calls.load(Ordering::Relaxed) }

    pub fn is_reached(&self) -> bool { self.reached.is_cancelled() }

    pub async fn reached(&self) { self.reached.cancelled().await }

    pub const fn is_crash(&self) -> bool { matches!(self.action, Action::Fault { fault, .. } if fault.is_crash()) }

    const fn is_cancellation(&self) -> bool { matches!(self.action, Action::Fault { fault: Fault::Cancellation, .. }) }

    // --- [CALLS]

    pub async fn call<T, E>(&self, effect: impl Future<Output = Result<T, E>>, lost: impl FnOnce() -> E) -> Result<T, E> { self.request(async { Ok(effect.await) }, lost).await? }

    pub(super) async fn request<T, E>(&self, effect: impl Future<Output = Result<T, E>>, lost: impl FnOnce() -> E) -> Result<T, E> {
        yield_now().await;
        let under_way = OptionFuture::from(self.is_crash().then(|| self.under_way.read())).await;
        let call = self.calls.fetch_add(1, Ordering::Relaxed);
        let answer = match self.action {
            Action::Fault { fault, at } if at == call || fault == Fault::Unreachable && call > at => match fault {
                Fault::LostRequest | Fault::Unreachable => {
                    self.reached.cancel();
                    Err(lost())
                }
                Fault::LostReply => {
                    drop(effect.await);
                    self.reached.cancel();
                    Err(lost())
                }
                Fault::CrashBefore => self.crash(ready(()), under_way).await,
                Fault::CrashAfter => self.crash(effect.map(drop), under_way).await,
                Fault::Cancellation => {
                    let answer = effect.await;
                    self.reached.cancel();
                    drop(self.under_way.write().await);
                    answer
                }
            },
            Action::Fault { fault, at } if fault.is_crash() && call > at => {
                drop(under_way);
                self.released.cancelled().await;
                Err(lost())
            }
            Action::Pause { side: Side::Before, at } if at == call => {
                self.pause().await;
                effect.await
            }
            Action::Pause { side: Side::After, at } if at == call => {
                let answer = effect.await?;
                self.pause().await;
                Ok(answer)
            }
            Action::Off | Action::Fault { .. } | Action::Pause { .. } => effect.await,
        };
        yield_now().await;
        answer
    }

    async fn crash<T, E>(&self, effect: impl Future<Output = ()>, under_way: Option<RwLockReadGuard<'_, ()>>) -> Result<T, E> {
        let stranded = self.released.drop_guard_ref();
        effect.await;
        drop(under_way);
        drop(self.under_way.write().await);
        stranded.disarm();
        self.reached.cancel();
        pending().await
    }

    async fn pause(&self) {
        self.reached.cancel();
        self.released.cancelled().await;
    }

    // --- [CONNECTIONS]

    pub fn silence(&self) { self.silenced.notify_waiters(); }

    // --- [PROGRAMS]

    pub async fn run<T>(&self, program: impl Future<Output = T>) -> Option<T> {
        let ends_program = self.is_crash() || self.is_cancellation() && !self.is_reached();
        tokio::select! {
            biased;
            () = self.reached(), if ends_program => None,
            output = program => Some(output),
        }
    }

    pub async fn interrupt<T, E>(&self, program: impl Future<Output = T>, stop: impl FnOnce() -> Result<(), E>) -> Result<Option<T>, E> {
        let _undelivered = OptionFuture::from(self.is_cancellation().then(|| self.under_way.read())).await;
        match self.run(program).await {
            Some(output) => Ok(Some(output)),
            None => stop().map(|()| None),
        }
    }
}

// --- [PAUSES]

#[derive(Debug, derive_more::Display)]
#[display("{point}")]
#[must_use = "a call pauses once the program runs in `during`"]
pub struct Pause {
    pub point: Arc<Failpoint>,
}

impl Pause {
    pub fn before(call: usize) -> Self { Self { point: Failpoint::new(Action::Pause { side: Side::Before, at: call }) } }

    pub fn after(call: usize) -> Self { Self { point: Failpoint::new(Action::Pause { side: Side::After, at: call }) } }

    pub async fn during<T>(self, program: impl Future<Output = T>) -> Result<Paused, Unreached<T>> {
        tokio::select! {
            biased;
            () = self.point.reached() => Ok(Paused(self.point)),
            output = program => Err(Unreached { point: self.point, output }),
        }
    }

    pub async fn before_each<E>(width: usize, trial: impl AsyncFn(Self) -> Result<(), E>) -> Result<usize, SweepError<E>> {
        each_call(width, |call| Self::before(call).point, async |point| trial(Self { point: Arc::clone(point) }).await).await
    }
}

#[derive(Debug)]
#[must_use = "the call waits until `resume`"]
pub struct Paused(Arc<Failpoint>);

impl Paused {
    pub fn resume(self) { self.0.released.cancel(); }
}

#[derive(Debug, derive_more::Display, derive_more::Error)]
#[display("the program ended with {output:?} before {point}")]
pub struct Unreached<T> {
    pub point: Arc<Failpoint>,
    pub output: T,
}

// --- [SWEEPS]

#[derive(Debug, derive_more::Display, derive_more::Error)]
#[display("{point}: {source}")]
pub struct SweepError<E> {
    pub point: Arc<Failpoint>,
    pub source: E,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn sweep<E>(fault: Fault, width: usize, trial: impl AsyncFn(&Arc<Failpoint>) -> Result<(), E>) -> Result<usize, SweepError<E>> { each_call(width, |call| fault.at(call), trial).await }

async fn each_call<E>(width: usize, inject: impl Fn(usize) -> Arc<Failpoint>, trial: impl AsyncFn(&Arc<Failpoint>) -> Result<(), E>) -> Result<usize, SweepError<E>> {
    let run = async |point: Arc<Failpoint>| match trial(&point).await {
        Ok(()) => Ok(point),
        Err(source) => Err(SweepError { point, source }),
    };
    let calls = run(Failpoint::off()).await?.calls();
    let faulted = stream::iter(0..calls).map(async |call| {
        let point = run(inject(call)).await?;
        assert_eq!(point.is_reached(), point.calls() > call, "the program ended while {point} was under way");
        Ok::<_, SweepError<E>>(usize::from(point.is_reached()))
    });
    let reached = faulted.buffer_unordered(width.max(1)).try_fold(0, async |reached, trial| Ok(reached + trial)).await?;
    assert_ne!(reached, 0, "the program made no call that a fault could reach");
    assert!(2 * reached >= calls, "the whole program makes {calls} calls, and only {reached} trials came as far as their fault");
    Ok(reached)
}
