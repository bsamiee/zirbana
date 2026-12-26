use core::future::pending;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use futures::future::join_all;
use tokio::{sync::RwLock, task::yield_now};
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
    killed: CancellationToken,
    released: CancellationToken,
}

impl Line {
    #[must_use]
    pub fn new(fault: Fault, at: usize) -> Self { Self { fault, at, calls: AtomicUsize::new(0), active: RwLock::new(()), killed: CancellationToken::new(), released: CancellationToken::new() } }

    #[must_use]
    pub fn intact() -> Self { Self::new(Fault::Unsent, usize::MAX) }

    #[must_use]
    pub fn met(&self) -> usize { self.calls.load(Ordering::Relaxed) }

    #[must_use]
    pub const fn lives(&self) -> bool { !matches!(self.fault, Fault::KilledBefore | Fault::KilledAfter) }

    pub async fn call<T, E>(&self, effect: impl Future<Output = Result<T, E>>, lost: impl FnOnce() -> E) -> Result<T, E> {
        yield_now().await;
        let active = self.active.read().await;
        let index = self.calls.fetch_add(1, Ordering::Relaxed);
        let fault = (index == self.at).then_some(self.fault);
        if fault == Some(Fault::Held) {
            self.killed.cancel();
            self.released.cancelled().await;
        }
        if index < self.at || (index > self.at && self.lives()) || matches!(fault, Some(Fault::Held | Fault::Dropped)) {
            let result = effect.await;
            if fault == Some(Fault::Dropped) {
                self.killed.cancel();
            }
            yield_now().await;
            return result;
        }
        if matches!(fault, Some(Fault::Unanswered | Fault::KilledAfter)) {
            drop(effect.await);
        }
        drop(active);
        if self.lives() {
            return Err(lost());
        }
        if fault.is_some() {
            drop(self.active.write().await);
            self.killed.cancel();
        }
        pending().await
    }

    pub fn release(&self) { self.released.cancel(); }

    pub async fn until_killed<T>(&self, work: impl Future<Output = T>) -> Option<T> { self.killed.run_until_cancelled(work).await }

    pub async fn once<T>(&self, work: impl Future<Output = T>) -> Option<T> { if self.killed.is_cancelled() { Some(work.await) } else { self.until_killed(work).await } }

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
        run(&line).await.map(|()| usize::from(line.met() > at)).map_err(|source| Broken { line, source })
    };
    let mut effects = 0;
    loop {
        let reached = join_all((effects..effects + width).map(run_at)).await.into_iter().sum::<Result<usize, _>>()?;
        effects += reached;
        if reached < width {
            assert_ne!(effects, 0, "the work performs no effect on this line");
            return Ok(effects);
        }
    }
}
