use core::future::ready;
use core::pin::pin;
use core::time::Duration;
use std::io;

use futures::{StreamExt, stream};
use tokio::time;

// --- [MODULES] -------------------------------------------------------------------------

mod launchd;
mod lima;

// --- [FIXTURES] ------------------------------------------------------------------------

async fn until<T, E: From<io::Error>>(within: Duration, read: impl AsyncFn() -> Result<Option<T>, E>) -> Result<T, E> {
    let ticks = stream::unfold(time::interval(Duration::from_millis(100)), async |mut interval: time::Interval| Some((interval.tick().await, interval)));
    let answers = ticks.then(|_| read()).filter_map(|outcome| ready(outcome.transpose()));
    time::timeout(within, pin!(answers).next()).await.map_err(io::Error::from)?.ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?
}
