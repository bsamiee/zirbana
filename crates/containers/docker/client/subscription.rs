use core::{ops::ControlFlow, pin::pin, time::Duration};
use std::{error::Report, sync::Arc};

use futures::{FutureExt, Stream, StreamExt, TryStreamExt, stream, stream::BoxStream};
use tokio::sync::Notify;

use crate::client::{Docker, pauses};
use crate::errors::DockerError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Interruption {
    Closed,
    Lost,
}

pub(crate) trait Subscription: Send + 'static {
    type Record: Send;
    type Item: Send;

    fn open(&mut self, docker: &Docker) -> BoxStream<'static, Result<Self::Record, DockerError>>;

    fn admit(&mut self, record: Self::Record) -> Result<ControlFlow<Vec<Self::Item>, Vec<Self::Item>>, DockerError>;

    fn resume(&mut self, docker: &Docker, interruption: Interruption) -> impl Future<Output = Result<ControlFlow<Vec<Self::Item>, Vec<Self::Item>>, DockerError>> + Send;
}

enum Link<Record> {
    Open(BoxStream<'static, Result<Record, DockerError>>),
    Interrupted(Interruption),
    Ended,
}

struct Connection<S: Subscription> {
    docker: Docker,
    subscription: S,
    link: Link<S::Record>,
    accepted: Arc<Notify>,
    was_accepted: bool,
}

impl<S: Subscription> Connection<S> {
    async fn next(mut self) -> Result<Option<(Vec<S::Item>, Self)>, DockerError> {
        let mut pauses = pin!(pauses(Duration::from_secs(1)));
        loop {
            let (link, items) = match &mut self.link {
                Link::Ended => return Ok(None),
                Link::Open(records) => {
                    let received = records.try_next().await;
                    self.was_accepted |= self.accepted.notified().now_or_never().is_some();
                    match received {
                        Ok(Some(record)) => match self.subscription.admit(record)? {
                            ControlFlow::Continue(items) => (None, items),
                            ControlFlow::Break(items) => (Some(Link::Ended), items),
                        },
                        Ok(None) => (Some(Link::Interrupted(Interruption::Closed)), Vec::new()),
                        Err(failure) if self.was_accepted && failure.is_disconnected() => {
                            tracing::debug!(error = %Report::new(&failure), "lost a stream from Docker, connecting again");
                            (Some(Link::Interrupted(Interruption::Lost)), Vec::new())
                        }
                        Err(failure) => return Err(failure),
                    }
                }
                Link::Interrupted(interruption) => {
                    pauses.next().await;
                    match self.subscription.resume(&self.docker, *interruption).await {
                        Ok(ControlFlow::Continue(items)) => (Some(Link::Open(self.subscription.open(&self.docker.notify_on_headers(Arc::clone(&self.accepted))))), items),
                        Ok(ControlFlow::Break(items)) => (Some(Link::Ended), items),
                        Err(failure) if failure.is_disconnected() => (Some(Link::Interrupted(Interruption::Lost)), Vec::new()),
                        Err(failure) => return Err(failure),
                    }
                }
            };
            link.into_iter().for_each(|link| self.link = link);
            if !items.is_empty() {
                return Ok(Some((items, self)));
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn subscribe<S: Subscription>(docker: &Docker, mut subscription: S) -> impl Stream<Item = Result<S::Item, DockerError>> + Send + use<S> {
    let accepted = Arc::new(Notify::new());
    let link = Link::Open(subscription.open(&docker.notify_on_headers(Arc::clone(&accepted))));
    let connection = Connection { docker: docker.clone(), subscription, link, accepted, was_accepted: false };
    stream::try_unfold(connection, Connection::next).map_ok(|items| stream::iter(items).map(Ok)).try_flatten()
}
