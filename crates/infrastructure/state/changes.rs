use core::time::Duration;
use std::sync::Arc;

use futures::future::OptionFuture;
use futures::stream::{self, BoxStream, Stream, StreamExt};
use object_store::path::Path;
use tokio::time::{Instant, sleep_until, timeout_at};

use crate::{errors::StateFailure, store::Store};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Debug)]
#[debug("Notices({prefix})")]
pub(crate) struct Notices {
    store: Arc<dyn Store>,
    prefix: Path,
    stream: Option<BoxStream<'static, ()>>,
}

impl Notices {
    pub(crate) fn new(store: &Arc<dyn Store>, prefix: &Path) -> Self { Self { store: Arc::clone(store), prefix: prefix.clone(), stream: None } }

    pub(crate) async fn next(&mut self, interval: Duration) {
        let due = Instant::now() + interval;
        match OptionFuture::from(self.stream.as_mut().map(|stream| timeout_at(due, stream.next()))).await {
            Some(Ok(Some(())) | Err(_)) => (),
            Some(Ok(None)) => {
                sleep_until(due).await;
                self.subscribe().await;
            }
            None => self.subscribe().await,
        }
    }

    async fn subscribe(&mut self) { self.stream = Some(self.store.watch(&self.prefix).await.unwrap_or_else(|_| stream::empty().boxed())); }
}

pub(crate) trait Versioned: Send + Sync + 'static {
    type Version: PartialEq + Send + Sync + 'static;

    fn place(&self) -> (&Arc<dyn Store>, &Path);

    fn version(&self, known: Option<&Self::Version>) -> impl Future<Output = Result<Self::Version, StateFailure>> + Send;
}

struct Observer<T: Versioned> {
    subject: T,
    notices: Notices,
    interval: Duration,
    known: Option<T::Version>,
}

impl<T: Versioned> Observer<T> {
    async fn change(&mut self) -> Result<(), StateFailure> {
        loop {
            self.notices.next(self.interval).await;
            let current = self.subject.version(self.known.as_ref()).await?;
            let is_changed = self.known.as_ref() != Some(&current);
            self.known = Some(current);
            if is_changed {
                break Ok(());
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn changes<T: Versioned>(subject: T, interval: Duration) -> impl Stream<Item = Result<(), StateFailure>> + Send {
    let (store, prefix) = subject.place();
    let notices = Notices::new(store, prefix);
    stream::unfold(Observer { subject, notices, interval, known: None }, async |mut observer| {
        let change = observer.change().await;
        Some((change, observer))
    })
}
