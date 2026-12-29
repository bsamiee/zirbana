use core::cell::Cell;
use core::future::pending;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use futures::future::OptionFuture;
use futures::stream::{self, StreamExt, TryStreamExt};
use tokio::sync::RwLock;
use tokio::task::yield_now;
use tokio_util::sync::CancellationToken;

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
    active: RwLock<()>,
    interception: CancellationToken,
    released: CancellationToken,
}

impl Line {
    #[must_use]
    pub fn new(fault: Fault, at: usize) -> Self { Self { fault, at, calls: AtomicUsize::new(0), active: RwLock::new(()), interception: CancellationToken::new(), released: CancellationToken::new() } }

    #[must_use]
    pub fn intact() -> Self { Self::new(Fault::Unsent, usize::MAX) }

    #[must_use]
    pub fn met(&self) -> usize { self.calls.load(Ordering::Relaxed) }

    #[must_use]
    pub fn intercepted(&self) -> bool { self.interception.is_cancelled() }

    pub async fn intercepted_request(&self) { self.interception.cancelled().await }

    #[must_use]
    pub const fn lives(&self) -> bool { !matches!(self.fault, Fault::KilledBefore | Fault::KilledAfter) }

    pub async fn call<T, E>(&self, effect: impl Future<Output = Result<T, E>>, lost: impl FnOnce() -> E) -> Result<T, E> { self.request(async { Ok(effect.await) }, lost).await? }

    pub(super) async fn request<T, E>(&self, effect: impl Future<Output = Result<T, E>>, lost: impl FnOnce() -> E) -> Result<T, E> {
        yield_now().await;
        let active = OptionFuture::from((!self.lives()).then(|| self.active.read())).await;
        let index = self.calls.fetch_add(1, Ordering::Relaxed);
        let result = match (index == self.at).then_some(self.fault) {
            Some(fault @ (Fault::Unsent | Fault::Unanswered)) => {
                drop(OptionFuture::from((fault == Fault::Unanswered).then_some(effect)).await.transpose()?);
                self.interception.cancel();
                return Err(lost());
            }
            Some(fault @ (Fault::KilledBefore | Fault::KilledAfter)) => {
                let cancelled = self.released.drop_guard_ref();
                drop(OptionFuture::from((fault == Fault::KilledAfter).then_some(effect)).await.transpose()?);
                drop(active);
                drop(self.active.write().await);
                cancelled.disarm();
                self.interception.cancel();
                pending().await
            }
            None if index > self.at && active.is_some() => {
                drop(active);
                self.released.cancelled().await;
                return Err(lost());
            }
            Some(Fault::Held) => {
                self.interception.cancel();
                self.released.cancelled().await;
                effect.await
            }
            Some(Fault::Dropped) => {
                let result = effect.await?;
                self.interception.cancel();
                drop(self.active.write().await);
                Ok(result)
            }
            None => effect.await,
        };
        yield_now().await;
        result
    }

    pub fn release(&self) { self.released.cancel(); }

    pub async fn interrupt<T, E>(&self, work: impl Future<Output = T>, stop: impl FnOnce() -> Result<(), E>) -> Result<Option<T>, E> {
        let _waiting = OptionFuture::from((self.fault == Fault::Dropped).then(|| self.active.read())).await;
        match self.until_killed(work).await {
            Some(output) => Ok(Some(output)),
            None => stop().map(|()| None),
        }
    }

    pub async fn until_killed<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        tokio::select! {
            biased;
            () = self.intercepted_request(), if !matches!(self.fault, Fault::Unsent | Fault::Unanswered) => None,
            output = work => Some(output),
        }
    }

    pub async fn once<T>(&self, work: impl Future<Output = T>) -> Option<T> { if self.intercepted() { Some(work.await) } else { self.until_killed(work).await } }

    pub async fn repeated<T, E>(&self, mut work: impl AsyncFnMut() -> Result<T, E>) -> Result<T, E> {
        match self.once(work()).await {
            Some(Ok(output)) => Ok(output),
            Some(Err(_)) | None => work().await,
        }
    }
}

#[derive(Debug, derive_more::Display, derive_more::Error)]
#[display("{line}: {source}")]
pub struct Broken<E> {
    pub line: Arc<Line>,
    pub source: E,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn sweep<E>(fault: Fault, width: usize, run: impl AsyncFn(&Arc<Line>) -> Result<(), E>) -> Result<usize, Broken<E>> {
    let run_at = async |at| {
        let line = Arc::new(Line::new(fault, at));
        run(&line)
            .await
            .map(|()| {
                let intercepted = line.intercepted();
                assert_eq!(intercepted, line.met() > at, "the selected request ended before {line} took effect");
                intercepted
            })
            .map_err(|source| Broken { line, source })
    };
    let ended = Cell::new(false);
    let trials = stream::iter((0..).take_while(|_| !ended.get())).map(run_at).buffer_unordered(width.max(1));
    let reached = trials
        .try_fold(0, async |reached, intercepted| {
            ended.update(|ended| ended || !intercepted);
            Ok(reached + usize::from(intercepted))
        })
        .await?;
    assert_ne!(reached, 0, "no request was intercepted by {fault:?}");
    Ok(reached)
}
