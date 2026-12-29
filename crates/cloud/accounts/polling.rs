use core::{ops::ControlFlow, time::Duration};

use backon::{BackoffBuilder, ExponentialBackoff, ExponentialBuilder};
use tokio::time::{Instant, sleep, timeout_at};

use crate::errors::ProviderError;

// --- [VALUES] --------------------------------------------------------------------------

pub const STEP_LIMIT: Duration = Duration::from_mins(10);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct PollingBackoff(ExponentialBackoff);

impl Default for PollingBackoff {
    fn default() -> Self { Self(ExponentialBuilder::new().with_jitter().with_max_delay(Duration::from_secs(15)).without_max_times().build()) }
}

impl PollingBackoff {
    pub fn after(&mut self, delay: Option<Duration>) -> Duration { delay.or_else(|| self.0.next()).unwrap_or_default() }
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
pub struct Deadline(Option<Instant>);

impl Deadline {
    #[must_use]
    pub fn after(within: Duration) -> Self { Self(Instant::now().checked_add(within)) }

    #[must_use]
    pub fn left(self) -> Duration { self.0.map_or(Duration::MAX, |end| end.saturating_duration_since(Instant::now())) }

    pub async fn run<T>(self, work: impl Future<Output = T>) -> Option<T> {
        match self.0 {
            Some(end) if end <= Instant::now() => None,
            Some(end) => timeout_at(end, work).await.ok(),
            None => Some(work.await),
        }
    }

    pub async fn poll<T, E, Observing>(self, mut observe: impl FnMut() -> Observing, expired: impl FnOnce(Option<E>) -> E) -> Result<T, E>
    where Observing: Future<Output = Result<ControlFlow<T, Pending<E>>, E>> {
        let (mut backoff, mut last) = (PollingBackoff::default(), None);
        while let Some(result) = self.run(async { observe().await }).await {
            let Pending { reason, after } = match result? {
                ControlFlow::Break(value) => return Ok(value),
                ControlFlow::Continue(pending) => pending,
            };
            last = Some(reason);
            let delay = after.unwrap_or_else(|| backoff.after(None).min((self.left() / 2).max(Duration::from_secs(1))));
            sleep(delay.min(self.left())).await;
        }
        Err(expired(last))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn uncontended<T, Sent>(is_contended: fn(&ProviderError) -> bool, mut send: impl FnMut() -> Sent + Send) -> Result<T, ProviderError>
where Sent: Future<Output = Result<T, ProviderError>> + Send {
    let (deadline, mut backoff) = (Deadline::after(Duration::from_mins(4)), PollingBackoff::default());
    loop {
        let refusal = match deadline.run(async { send().await }).await {
            Some(Err(error)) if is_contended(&error) => error,
            Some(result) => return result,
            None => return Err(ProviderError::TimedOut.unconfirmed()),
        };
        let delay = backoff.after(refusal.retry_after());
        if delay >= deadline.left() {
            return Err(refusal);
        }
        sleep(delay).await;
        if deadline.left().is_zero() {
            return Err(refusal);
        }
    }
}
