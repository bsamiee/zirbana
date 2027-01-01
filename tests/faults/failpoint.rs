use core::future::{pending, ready};
use core::pin::{Pin, pin};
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
    DelayedRequest,
    DelayedReply,
    Unreachable,
    CrashBefore,
    CrashAfter,
    Cancellation,
}

impl Fault {
    pub fn at(self, call: usize) -> Arc<Failpoint> { Failpoint::new(Some((self, call))) }

    const fn is_crash(self) -> bool { matches!(self, Self::CrashBefore | Self::CrashAfter) }
}

#[derive(Debug, derive_more::Display)]
#[display("{}", fault.map_or_else(|| "no fault".to_owned(), |(fault, at)| format!("{fault} at call {at}")))]
pub struct Failpoint {
    fault: Option<(Fault, usize)>,
    calls: AtomicUsize,
    under_way: RwLock<()>,
    reached: CancellationToken,
    released: CancellationToken,
    pub(super) silenced: Notify,
}

impl Failpoint {
    pub fn off() -> Arc<Self> { Self::new(None) }

    pub fn calls(&self) -> usize { self.calls.load(Ordering::Relaxed) }
    pub fn is_reached(&self) -> bool { self.reached.is_cancelled() }
    pub async fn reached(&self) { self.reached.cancelled().await }
    pub const fn is_crash(&self) -> bool { matches!(self.fault, Some((fault, _)) if fault.is_crash()) }

    pub async fn call<T, E>(&self, effect: impl Future<Output = Result<T, E>>, lost: impl FnOnce() -> E) -> Result<T, E> { self.request(async { Ok(effect.await) }, lost).await? }

    pub fn silence(&self) { self.silenced.notify_waiters(); }

    pub async fn run<T>(&self, program: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            () = self.reached(), if self.ends_program() => None,
            output = program => Some(output),
        }
    }

    pub fn preempt<T, R>(&self, program: impl Future<Output = T>, rival: impl Future<Output = R>) -> impl Future<Output = (Option<T>, R)> {
        let (program, rival) = (Box::pin(program), Box::pin(rival));
        async move { self.around(self.run(program), rival).await }
    }

    pub async fn interrupt<T, E>(&self, program: impl Future<Output = T>, stop: impl FnOnce() -> Result<(), E>) -> Result<Option<T>, E> {
        let _undelivered = OptionFuture::from(self.is_cancellation().then(|| self.under_way.read())).await;
        match self.run(program).await {
            Some(output) => Ok(Some(output)),
            None => stop().map(|()| None),
        }
    }

    pub(super) async fn request<T, E>(&self, effect: impl Future<Output = Result<T, E>>, lost: impl FnOnce() -> E) -> Result<T, E> {
        yield_now().await;
        let under_way = OptionFuture::from(self.is_crash().then(|| self.under_way.read())).await;
        let call = self.calls.fetch_add(1, Ordering::Relaxed);
        let answer = match self.fault {
            Some((fault, at)) if at == call || fault == Fault::Unreachable && call > at => match fault {
                Fault::LostRequest | Fault::Unreachable => {
                    self.reached.cancel();
                    Err(lost())
                }
                Fault::LostReply => {
                    drop(effect.await);
                    self.reached.cancel();
                    Err(lost())
                }
                Fault::DelayedRequest => {
                    self.hold().await;
                    effect.await
                }
                Fault::DelayedReply => {
                    let answer = effect.await?;
                    self.hold().await;
                    Ok(answer)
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
            Some((fault, at)) if fault.is_crash() && call > at => {
                drop(under_way);
                self.released.cancelled().await;
                Err(lost())
            }
            None | Some(_) => effect.await,
        };
        yield_now().await;
        answer
    }

    fn new(fault: Option<(Fault, usize)>) -> Arc<Self> {
        Arc::new(Self { fault, calls: AtomicUsize::new(0), under_way: RwLock::new(()), reached: CancellationToken::new(), released: CancellationToken::new(), silenced: Notify::new() })
    }

    const fn is_cancellation(&self) -> bool { matches!(self.fault, Some((Fault::Cancellation, _))) }
    fn ends_program(&self) -> bool { self.is_crash() || self.is_cancellation() && !self.is_reached() }

    async fn crash<T, E>(&self, effect: impl Future<Output = ()>, under_way: Option<RwLockReadGuard<'_, ()>>) -> Result<T, E> {
        let stranded = self.released.drop_guard_ref();
        effect.await;
        drop(under_way);
        drop(self.under_way.write().await);
        stranded.disarm();
        self.reached.cancel();
        pending().await
    }

    async fn hold(&self) {
        self.reached.cancel();
        self.released.cancelled().await;
    }

    async fn around<T, R>(&self, program: impl Future<Output = T>, rival: impl Future<Output = R>) -> (T, R) {
        let mut program = pin!(program);
        let early = tokio::select! {
            biased;
            output = program.as_mut() => Some(output),
            () = self.reached(), if !self.ends_program() => None,
        };
        let answer = rival.await;
        self.released.cancel();
        let output = if let Some(output) = early { output } else { program.await };
        (output, answer)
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
    pub fn before(call: usize) -> Self { Self { point: Fault::DelayedRequest.at(call) } }
    pub fn after(call: usize) -> Self { Self { point: Fault::DelayedReply.at(call) } }

    pub async fn during<T>(self, program: impl Future<Output = T>) -> Result<Paused, Unreached<T>> {
        tokio::select! {
            biased;
            () = self.point.reached() => Ok(Paused(self.point)),
            output = program => Err(Unreached { point: self.point, output }),
        }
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

#[derive(Debug, derive_more::Display)]
#[display("{first} of the first program and {second} of the second")]
pub struct Interleaving {
    pub first: Arc<Failpoint>,
    pub second: Arc<Failpoint>,
}

impl Interleaving {
    pub fn run<First, Second>(&self, first: impl Future<Output = First>, second: impl Future<Output = Second>) -> impl Future<Output = (First, Second)> {
        let (first, second) = (Box::pin(first), Box::pin(second));
        async move {
            let ended = CancellationToken::new();
            let first = async {
                let _ended = ended.drop_guard_ref();
                first.await
            };
            let beginning = async {
                tokio::select! { () = self.first.reached() => (), () = ended.cancelled() => () }
                second.await
            };
            let finishing = async {
                self.first.released.cancel();
                ended.cancelled().await;
            };
            let (first, (second, ())) = tokio::join!(first, self.second.around(beginning, finishing));
            (first, second)
        }
    }
}

#[derive(Debug, derive_more::Display, derive_more::Error)]
#[display("{point}: {source}")]
pub struct SweepError<E, At = Arc<Failpoint>> {
    pub point: At,
    #[error(not(source))]
    pub source: E,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn boxed<F: Future>(making: impl FnOnce() -> F) -> Pin<Box<F>> { Box::pin(making()) }

pub async fn sweep<E>(fault: Fault, width: usize, trial: impl AsyncFn(&Arc<Failpoint>) -> Result<(), E>) -> Result<(), SweepError<E>> {
    let run = async |point: Arc<Failpoint>| match boxed(|| trial(&point)).await {
        Ok(()) => Ok(point),
        Err(source) => Err(SweepError { point, source }),
    };
    let calls = run(Failpoint::off()).await?.calls();
    let faulted = stream::iter(0..calls).map(async |call| {
        let point = run(fault.at(call)).await?;
        assert_eq!(point.is_reached(), point.calls() > call, "the program ended while {point} was under way");
        Ok::<_, SweepError<E>>(usize::from(point.is_reached()))
    });
    let reached = faulted.buffer_unordered(width.max(1)).try_fold(0, async |reached, trial| Ok(reached + trial)).await?;
    assert_ne!(reached, 0, "the program made no call that a fault could reach");
    assert!(2 * reached >= calls, "the whole program makes {calls} calls, and only {reached} trials came as far as their fault");
    Ok(())
}

pub async fn interleave<E>(trial: impl AsyncFn(&Interleaving) -> Result<(), E>) -> Result<(), SweepError<E, Interleaving>> {
    let (mut first, mut second) = (0, 0);
    loop {
        let point = Interleaving { first: Fault::DelayedRequest.at(first), second: Fault::DelayedRequest.at(second) };
        if let Err(source) = trial(&point).await {
            break Err(SweepError { point, source });
        }
        (first, second) = match (point.first.is_reached(), point.second.is_reached()) {
            (_, true) => (first, second + 1),
            (true, false) => (first + 1, 0),
            (false, false) => {
                assert_ne!(first, 0, "the first program made no call at which it could wait");
                break Ok(());
            }
        };
    }
}
