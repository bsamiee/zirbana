use core::{num::NonZero, ops::ControlFlow, time::Duration};

use backon::{BackoffBuilder, ExponentialBackoff, ExponentialBuilder, Retryable};
use tokio::time::{Instant, sleep, timeout_at};

use crate::errors::{ProviderError, Status};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default)]
pub struct Limits {
    pub concurrency: NonZero<usize> = NonZero::new(16).unwrap(),
    pub repeats: usize = 3,
    pub pauses: ExponentialBuilder = ExponentialBuilder::new().with_jitter().with_max_delay(Duration::from_secs(15)).without_max_times(),
    pub throttling: Duration = Duration::from_mins(1),
    pub contention: Duration = Duration::from_mins(4),
    pub propagation: Duration = Duration::from_mins(5),
    pub step: Duration = Duration::from_mins(10),
}

#[derive(Debug)]
pub struct PollingBackoff(ExponentialBackoff);

impl PollingBackoff {
    pub fn within(&mut self, asked: Option<Duration>, left: Duration) -> Duration {
        let own = || self.0.next().unwrap_or_default().min((left / 2).max(Duration::from_secs(1)));
        asked.filter(|asked| !asked.is_zero()).unwrap_or_else(own)
    }
}

impl From<ExponentialBuilder> for PollingBackoff {
    fn from(pauses: ExponentialBuilder) -> Self { Self(pauses.build()) }
}

#[derive(Debug)]
pub struct Pending<E> {
    pub reason: E,
    pub after: Option<Duration>,
}

impl From<ProviderError> for Pending<ProviderError> {
    fn from(reason: ProviderError) -> Self {
        let after = reason.retry_after();
        Self { reason, after }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Deadline {
    end: Option<Instant>,
    pauses: ExponentialBuilder,
}

impl Deadline {
    pub fn after(within: Duration) -> Self { Self::with(within, Limits::default().pauses) }
    pub fn with(within: Duration, pauses: ExponentialBuilder) -> Self { Self { end: Instant::now().checked_add(within), pauses } }

    pub fn left(self) -> Duration { self.end.map_or(Duration::MAX, |end| end.saturating_duration_since(Instant::now())) }

    pub async fn run<T>(self, work: impl Future<Output = T>) -> Option<T> {
        match self.end {
            Some(end) if end <= Instant::now() => None,
            Some(end) => timeout_at(end, work).await.ok(),
            None => Some(work.await),
        }
    }

    pub async fn poll<T, E, Observing>(self, mut observe: impl FnMut() -> Observing, expired: impl FnOnce(Option<E>) -> E) -> Result<T, E>
    where Observing: Future<Output = Result<ControlFlow<T, Pending<E>>, E>> {
        let (mut backoff, mut last) = (PollingBackoff::from(self.pauses), None);
        while let Some(result) = self.run(async { observe().await }).await {
            let Pending { reason, after } = match result? {
                ControlFlow::Break(value) => return Ok(value),
                ControlFlow::Continue(pending) => pending,
            };
            last = Some(reason);
            sleep(backoff.within(after, self.left()).min(self.left())).await;
        }
        Err(expired(last))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn uncontended<T, Sent>(limits: Limits, contention: Status, send: impl FnMut() -> Sent + Send) -> Result<T, ProviderError>
where Sent: Future<Output = Result<T, ProviderError>> + Send {
    let deadline = Deadline::after(limits.contention);
    let pause = |refusal: &ProviderError, planned: Option<Duration>| refusal.retry_after().filter(|asked| !asked.is_zero()).or(planned).filter(|pause| *pause < deadline.left());
    send.retry(limits.pauses).when(|refusal: &ProviderError| refusal.status() == contention).adjust(pause).await
}
