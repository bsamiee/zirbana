use core::num::NonZero;
use std::collections::BTreeSet;

use jiff::Timestamp;
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;
use zirbana_accounts::{ProviderError, Recorded, Supplier};
use zirbana_accounts_tests::{Internet, Outcome, bought, census, converges};
use zirbana_managed_databases::servers::{Access, Capacity, Change, Engine, Login, Origin, Request, Server, Source};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) const REMOVAL: Uuid = Uuid::from_u128(7);

#[derive(Clone)]
pub(crate) struct Order {
    capacity: Capacity,
    administrator: Option<Login>,
    source: Option<(String, Point)>,
}

#[derive(Clone)]
pub(crate) enum Point {
    Backup(String),
    Time(Timestamp),
}

impl From<&str> for Point {
    fn from(backup: &str) -> Self { Self::Backup(backup.to_owned()) }
}

impl From<Timestamp> for Point {
    fn from(at: Timestamp) -> Self { Self::Time(at) }
}

impl Order {
    pub(crate) fn new(size: &str, administrator: Option<Login>) -> Self { Self { capacity: capacity(size, Some(2), Some(100)), administrator, source: None } }

    pub(crate) fn restored(&self, server: &str, point: impl Into<Point>) -> Self {
        Self { capacity: capacity(&self.capacity.size, None, None), administrator: None, source: Some((server.to_owned(), point.into())) }
    }

    pub(crate) fn request(&self) -> Request<'_> {
        let (name, origin) = match &self.source {
            None => ("orders", Origin::Empty { version: Some("18"), administrator: self.administrator.as_ref() }),
            Some((server, Point::Backup(backup))) => ("copy", Origin::Backup { server, backup }),
            Some((server, Point::Time(at))) => ("copy", Origin::Time { server, at: *at }),
        };
        Request { name, engine: Engine::Postgres, origin, capacity: &self.capacity, network: None, sources: None }
    }
}

pub(crate) fn capacity(size: &str, nodes: Option<u32>, gibibytes: Option<u64>) -> Capacity {
    Capacity { size: size.to_owned(), nodes: nodes.and_then(NonZero::new), storage_bytes: gibibytes.and_then(|count| NonZero::new(count << 30)) }
}

// --- [LAWS]

pub(crate) async fn changes_what_is_stated_alone(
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
        let held = Recorded { identity: found.identity, owner: Some(Uuid::new_v4()), account: None };
        servers.adopt(&held, None).await?;
        Ok(held)
    };
    for (asked, want) in [(capacity(larger, None, Some(50)), capacity(larger, Some(2), Some(100))), (capacity(larger, Some(1), Some(200)), capacity(larger, Some(1), Some(200)))] {
        let resize = async |held: &Recorded| Ok(servers.change(held, &Change::Resize(&asked), Uuid::new_v4()).await.map(drop)?);
        let reached = async |held: &Recorded| {
            let left = servers.require(held).await?.observed.capacity;
            assert_eq!(left.as_ref(), Some(&want), "a server on 2 nodes with 100 GiB, asked for {asked}");
            Ok(left)
        };
        converges(internet, adopted, resize, reached).await?;
    }
    let sources = async |held: &Recorded| Ok::<_, ProviderError>(servers.require(held).await?.observed.sources.unwrap_or_default());
    for wanted in Vec::<BTreeSet<Source>>::deserialize(admitted)? {
        let admit = async |held: &Recorded| {
            let former = sources(held).await?;
            let answer = servers.change(held, &Change::Admit(&wanted), Uuid::new_v4()).await;
            let left = sources(held).await?;
            assert!(former.intersection(&wanted).all(|source| left.contains(source)), "{former:?} became {left:?} on the way to {wanted:?}");
            Ok(answer.map(drop)?)
        };
        let reached = async |held: &Recorded| {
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
        let changed = servers.change(&held, &Change::Admit(&stated), Uuid::new_v4()).await;
        let ordered = servers.create(Request { sources: Some(&stated), ..order.request() }, Uuid::new_v4()).await;
        let refusals = [changed, ordered].map(|answer| answer.err().and_then(|error| error.refusal()).is_some());
        assert_eq!((refusals, internet.written()), ([true; 2], 0), "a change and an order that state {stated:?}, and what was sent");
    }
    Ok(())
}

pub(crate) async fn leaves_one_copy(internet: &Internet, servers: &dyn Access, order: &Order, copy: &str) -> Outcome {
    let opened = async || {
        let owner = Uuid::new_v4();
        Ok(Recorded { identity: bought::<Server>(servers, order.request(), owner).await?.identity, owner: Some(owner), account: None })
    };
    let supplier: &dyn Supplier<Server> = servers;
    let left = async |_: &Recorded| {
        let copies = servers.backups("orders").await?.into_iter().map(|held| held.id).collect::<Vec<_>>();
        assert_eq!(copies, [copy], "backups of a server that was removed");
        Ok(bought::<Server>(servers, order.restored("orders", copy).request(), Uuid::new_v4()).await?.name)
    };
    converges(internet, opened, async |held| Ok(supplier.remove(held, REMOVAL).await.map(drop)?), left).await
}
