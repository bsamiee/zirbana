use core::error::Error;
use core::fmt::Debug;
use core::future::{pending, poll_fn};
use core::iter::repeat_n;
use core::pin::{Pin, pin};
use core::sync::atomic::{AtomicUsize, Ordering};
use core::task::Poll;
use std::io;
use std::sync::Arc;

use futures::FutureExt;
use futures::future::{LocalBoxFuture, join_all, maybe_done};
use proptest::collection::vec;
use proptest::prelude::{Strategy, any, prop_oneof};
use proptest::sample::Index;
use proptest::test_runner::TestCaseError;
use tempfile::TempDir;
use tokio::runtime::Builder;
use tokio::sync::RwLock;
use tokio::task::yield_now;
use tokio_util::sync::CancellationToken;

// --- [MODULES] -------------------------------------------------------------------------

pub mod wire;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    Unsent,
    Unanswered,
    KilledBefore,
    KilledAfter,
    Dropped,
    Held,
}

#[derive(Debug, derive_more::Display)]
#[display("{fault:?} at effect {at}")]
pub struct Line {
    fault: Fault,
    at: usize,
    calls: AtomicUsize,
    sending: RwLock<()>,
    killed: CancellationToken,
    released: CancellationToken,
}

#[derive(Debug, derive_more::Display, derive_more::Error)]
#[display("{line}: {source}")]
pub struct Broken<E> {
    pub line: Arc<Line>,
    pub source: E,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Line {
    #[must_use]
    pub fn new(fault: Fault, at: usize) -> Self { Self { fault, at, calls: AtomicUsize::new(0), sending: RwLock::new(()), killed: CancellationToken::new(), released: CancellationToken::new() } }

    #[must_use]
    pub fn intact() -> Self { Self::new(Fault::Unsent, usize::MAX) }

    #[must_use]
    pub fn met(&self) -> usize { self.calls.load(Ordering::Relaxed) }

    #[must_use]
    pub const fn lives(&self) -> bool { !matches!(self.fault, Fault::KilledBefore | Fault::KilledAfter) }

    pub async fn call<T, E>(&self, effect: impl Future<Output = Result<T, E>>, lost: impl FnOnce() -> E) -> Result<T, E> {
        yield_now().await;
        let sending = self.sending.read().await;
        let call = self.calls.fetch_add(1, Ordering::Relaxed);
        if call == self.at && self.fault == Fault::Held {
            self.killed.cancel();
            self.released.cancelled().await;
        }
        if call < self.at || (call > self.at && self.lives()) || matches!(self.fault, Fault::Dropped | Fault::Held) {
            let answer = effect.await;
            if call == self.at {
                self.killed.cancel();
            }
            yield_now().await;
            return answer;
        }
        if call == self.at && matches!(self.fault, Fault::Unanswered | Fault::KilledAfter) {
            drop(effect.await);
        }
        drop(sending);
        if self.lives() {
            return Err(lost());
        }
        if call == self.at {
            drop(self.sending.write().await);
            self.killed.cancel();
        }
        pending().await
    }

    pub fn release(&self) { self.released.cancel(); }

    pub async fn until_killed<T>(&self, work: impl Future<Output = T>) -> Option<T> { self.killed.run_until_cancelled(work).await }

    pub async fn once<T>(&self, work: impl Future<Output = T>) -> Option<T> { if self.killed.is_cancelled() { Some(work.await) } else { self.until_killed(work).await } }

    pub async fn repeated<T, E>(&self, mut work: impl AsyncFnMut() -> Result<T, E>) -> Result<T, E> {
        match self.once(work()).await {
            Some(Ok(done)) => Ok(done),
            Some(Err(_)) | None => work().await,
        }
    }
}

pub async fn sweep<E>(fault: Fault, width: usize, run: impl AsyncFn(&Arc<Line>) -> Result<(), E>) -> Result<usize, Broken<E>> {
    let cut = async |at| {
        let line = Arc::new(Line::new(fault, at));
        run(&line).await.map_err(|source| Broken { line: Arc::clone(&line), source })?;
        Ok(line.met() > at)
    };
    let mut met = 0;
    loop {
        let points = join_all((met..met + width).map(cut)).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let reached = points.into_iter().filter(|is_met| *is_met).count();
        met += reached;
        if reached < width {
            assert_ne!(met, 0, "the work performs no effect on this line");
            return Ok(met);
        }
    }
}

pub fn unflushed() -> io::Result<TempDir> {
    TempDir::new_in(cfg_select! {
        target_os = "linux" => "/dev/shm",
        _ => std::env::temp_dir(),
    })
}

pub fn ran<T>(work: impl Future<Output = Result<T, Box<dyn Error + Send + Sync>>>) -> Result<T, TestCaseError> {
    let ran = Builder::new_current_thread().enable_all().build().map_err(Into::into).and_then(|runtime| runtime.block_on(work));
    ran.map_err(|failure| TestCaseError::fail(failure.to_string()))
}

pub fn paused<T>(work: impl Future<Output = T>) -> io::Result<T> { Ok(Builder::new_current_thread().enable_time().start_paused(true).build()?.block_on(work)) }

pub async fn abandoned<T>(polls: usize, work: impl Future<Output = T>) -> Option<T> {
    let (mut work, mut left) = (pin!(work), polls);
    poll_fn(|context| match (work.as_mut().poll(context), left.checked_sub(1)) {
        (Poll::Ready(answer), _) => Poll::Ready(Some(answer)),
        (Poll::Pending, None) => Poll::Ready(None),
        (Poll::Pending, Some(fewer)) => {
            left = fewer;
            Poll::Pending
        }
    })
    .await
}

pub async fn overtaken<First, Second>(polls: usize, first: impl Future<Output = First>, second: impl Future<Output = Second>) -> (First, Second, bool) {
    let mut first = pin!(first);
    let early = abandoned(polls, first.as_mut()).await;
    let (is_early, second) = (early.is_some(), second.await);
    (if let Some(answer) = early { answer } else { first.await }, second, is_early)
}

pub fn order() -> impl Strategy<Value = Vec<Index>> {
    let burst = (any::<Index>(), prop_oneof![1_usize..4, 1_usize..200]);
    vec(burst, 0..16).prop_map(|bursts| bursts.into_iter().flat_map(|(actor, polls)| repeat_n(actor, polls)).collect())
}

pub async fn interleaved<T>(order: &[Index], actors: impl IntoIterator<Item = LocalBoxFuture<'_, T>>) -> Vec<T> {
    let mut actors = actors.into_iter().map(maybe_done).collect::<Vec<_>>();
    for next in order {
        poll_fn(|context| Poll::Ready(next.get_mut(&mut actors).poll_unpin(context).is_ready())).await;
    }
    join_all(&mut actors).await;
    actors.iter_mut().filter_map(|actor| Pin::new(actor).take_output()).collect()
}
