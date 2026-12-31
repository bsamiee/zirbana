use core::mem::{Discriminant, discriminant};
use core::time::Duration;
use std::collections::BTreeMap;
use std::sync::Arc;

use futures::future::OptionFuture;
use futures::stream::{self, BoxStream, Stream, StreamExt};
use object_store::{UpdateVersion, path::Path};
use tokio::time::{Instant, sleep_until, timeout_at};
use uuid::Uuid;

use crate::errors::StateFailure;
use crate::head::{Contents, Head, Stage};
use crate::partition::Partition;
use crate::scope::Scope;
use crate::store::{Since, Store};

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

#[derive(Debug, Clone, Default)]
struct Version {
    head: Option<(UpdateVersion, Arc<Head>)>,
    logs: BTreeMap<Uuid, u64>,
}

impl Version {
    fn seen(&self) -> Option<(Discriminant<Stage>, Option<&Uuid>, Option<&Contents>)> { self.head.as_ref().map(|(_, head)| (discriminant(&head.stage), head.lineage.last(), head.contents())) }
}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool { self.seen() == other.seen() && self.logs == other.logs }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Partition {
    pub fn changes(&self, scope: &Scope, interval: Duration) -> impl Stream<Item = Result<(), StateFailure>> + Send + use<> {
        let watching = (self.clone(), scope.clone(), Notices::new(&self.store, &self.root), interval, None::<Version>);
        stream::unfold(watching, async |(partition, scope, mut notices, interval, mut known)| {
            let change = loop {
                notices.next(interval).await;
                match partition.version(&scope, known.as_ref()).await {
                    Ok(current) if known.as_ref() == Some(&current) => known = Some(current),
                    Ok(current) => {
                        known = Some(current);
                        break Ok(());
                    }
                    Err(failure) => break Err(failure),
                }
            };
            Some((change, (partition, scope, notices, interval, known)))
        })
    }

    async fn version(&self, scope: &Scope, known: Option<&Version>) -> Result<Version, StateFailure> {
        let (object, known) = (self.head(), known.and_then(|known| known.head.as_ref()));
        let head = match self.store.read_since(object.path(), known.map(|(version, _)| version)).await? {
            Since::Unchanged => known.cloned(),
            Since::Changed(stored) => stored.map(|stored| object.decode(&stored.bytes).map(|head| (stored.version, Arc::new(head)))).transpose()?.filter(|(_, head)| !head.is_removed()),
        };
        let claims = head.iter().flat_map(|(_, head)| head.claims()).filter(|record| scope.conflict(&record.scope).is_some()).map(|record| record.id).collect::<Vec<_>>();
        let listed = if claims.is_empty() { Vec::new() } else { self.list_claims().await? };
        let logs = claims.into_iter().map(|claim| (claim, self.last_entry(claim, &listed).unwrap_or_default())).collect();
        Ok(Version { head, logs })
    }
}
