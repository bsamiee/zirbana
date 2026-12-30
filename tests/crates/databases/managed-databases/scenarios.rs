use core::{num::NonZero, time::Duration};
use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;
use zirbana_accounts::{ObjectReference, ProviderError, Supplier};
use zirbana_accounts_tests::{Internet, Outcome, bought, census, converges};
use zirbana_managed_databases::copies::CopyOrder;
use zirbana_managed_databases::servers::{Access, Capacity, Change, Engine, Login, Origin, Point, Request, Server, Source, SourceChange};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) const REMOVAL: Uuid = Uuid::from_u128(7);

#[derive(Clone)]
pub(crate) struct Order {
    capacity: Capacity,
    administrator: Option<Login>,
    source: Option<(String, Point)>,
    sources: Option<BTreeSet<Source>>,
}

impl Order {
    pub(crate) fn new(size: &str, administrator: Option<Login>) -> Self { Self { capacity: capacity(size, Some(2), Some(100)), administrator, source: None, sources: None } }

    pub(crate) fn admitting(self, sources: impl IntoIterator<Item = Source>) -> Self { Self { sources: Some(sources.into_iter().collect()), ..self } }

    pub(crate) fn restored(&self, server: &str, point: Point) -> Self {
        Self { capacity: capacity(&self.capacity.size, None, None), administrator: None, source: Some((server.to_owned(), point)), sources: None }
    }

    pub(crate) fn request(&self) -> Request<'_> {
        let (name, origin) = match &self.source {
            None => ("orders", Origin::Empty { engine: Engine::Postgres, version: Some("18"), administrator: self.administrator.as_ref() }),
            Some((server, point)) => ("copy", Origin::Restored { server, point }),
        };
        Request { name, origin, capacity: &self.capacity, network: None, sources: self.sources.as_ref(), .. }
    }
}

pub(crate) fn capacity(size: &str, nodes: Option<u32>, gibibytes: Option<u64>) -> Capacity {
    Capacity { size: size.to_owned(), nodes: nodes.and_then(NonZero::new), storage_bytes: gibibytes.and_then(|count| NonZero::new(count << 30)), .. }
}

// --- [RESIZE_AND_ACCESS]

pub(crate) async fn resizes_and_replaces_firewall_rules(
    internet: &Internet,
    servers: &dyn Supplier<Server>,
    order: &Order,
    larger: &str,
    stage: impl AsyncFn() -> Outcome,
    [admitted, refused]: [Value; 2],
) -> Outcome {
    let adopted = async || {
        stage().await?;
        let found = census(servers).await?.into_iter().next().ok_or("the account holds no server")?;
        let held = ObjectReference::new::<Server>(found.identity, Some(Uuid::new_v4()));
        servers.adopt(&held, None).await?;
        Ok(held)
    };
    for (asked, want) in [(capacity(larger, None, Some(50)), capacity(larger, Some(2), Some(100))), (capacity(larger, Some(1), Some(200)), capacity(larger, Some(1), Some(200)))] {
        let resize = async |held: &ObjectReference| Ok(servers.settle(held, &Change { capacity: Some(&asked), .. }, Uuid::new_v4(), servers.limits().step).await.map(drop)?);
        let reached = async |held: &ObjectReference| {
            let left = servers.require(held).await?.observed.capacity;
            assert_eq!(left.as_ref(), Some(&want), "a server on 2 nodes with 100 GiB, asked for {asked}");
            Ok(left)
        };
        converges(internet, adopted, resize, reached).await?;
    }
    let sources = async |held: &ObjectReference| Ok::<_, ProviderError>(servers.require(held).await?.observed.sources.unwrap_or_default());
    for wanted in Vec::<BTreeSet<Source>>::deserialize(admitted)? {
        let admit = async |held: &ObjectReference| {
            let former = sources(held).await?;
            let answer = servers.settle(held, &Change { sources: Some(SourceChange::Replace(&wanted)), .. }, Uuid::new_v4(), servers.limits().step).await;
            let left = sources(held).await?;
            assert!(former.intersection(&wanted).all(|source| left.contains(source)), "{former:?} became {left:?} on the way to {wanted:?}");
            Ok(answer.map(drop)?)
        };
        let reached = async |held: &ObjectReference| {
            let left = sources(held).await?;
            assert_eq!(left, wanted, "sources a change left");
            Ok(left)
        };
        converges(internet, adopted, admit, reached).await?;
    }
    internet.reset().await?;
    let held = adopted().await?;
    for stated in Vec::<BTreeSet<Source>>::deserialize(refused)? {
        internet.written();
        let changed = servers.change(&held, &Change { sources: Some(SourceChange::Replace(&stated)), .. }, Uuid::new_v4()).await;
        let ordered = servers.create(Request { sources: Some(&stated), ..order.request() }, Uuid::new_v4()).await;
        let refusals = [changed, ordered].map(|answer| answer.err().and_then(|error| error.refusal()).is_some());
        assert_eq!((refusals, internet.written()), ([true; 2], 0), "a change and an order that state {stated:?}, and what was sent");
    }
    Ok(())
}

// --- [RESTORATION]

pub(crate) async fn retains_a_restorable_backup(internet: &Internet, servers: &dyn Access, order: &Order, copy: &str) -> Outcome {
    let opened = async || {
        let owner = Uuid::new_v4();
        Ok(ObjectReference::new::<Server>(bought::<Server>(servers, order.request(), owner).await?.identity, Some(owner)))
    };
    let supplier: &dyn Supplier<Server> = servers;
    let left = async |_: &ObjectReference| {
        let copies = servers.backups("orders").await?.into_iter().map(|held| held.id).collect::<Vec<_>>();
        assert_eq!(copies, [copy], "backups of a server that was removed");
        Ok(bought::<Server>(servers, order.restored("orders", Point::Backup(copy.to_owned())).request(), Uuid::new_v4()).await?.name)
    };
    converges(internet, opened, async |held| Ok(supplier.remove(held, REMOVAL).await.map(drop)?), left).await
}

// --- [COPIES]

pub(crate) async fn discards_an_unfinished_copy(internet: &Internet, servers: &dyn Access, order: &Order) -> Outcome<String> {
    internet.reset().await?;
    let supplier: &dyn Supplier<Server> = servers;
    let (owner, holder) = (Uuid::new_v4(), Uuid::new_v4());
    let original = bought::<Server>(servers, order.request(), owner).await?;
    let source = supplier.record(&original, Some(owner)).await?;
    let copying = CopyOrder::prepare(servers, &source, Point::Latest).await?.temporary(servers, "2127-01-01T00:00:00Z".parse()?)?;
    let copy = bought::<Server>(servers, copying.request("copy"), holder).await?;
    copying.discard(servers, "copy", holder, REMOVAL, Duration::from_mins(1)).await?;
    copying.discard(servers, "copy", holder, REMOVAL, Duration::from_mins(1)).await?;
    let left = census(supplier).await?.into_iter().find(|server| server.identity == copy.identity);
    assert_eq!((left, supplier.require(&source).await?), (None, original), "a copy that was discarded, and its source");
    Ok(copy.identity.id)
}
