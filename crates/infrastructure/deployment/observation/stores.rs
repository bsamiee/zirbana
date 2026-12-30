use std::collections::BTreeSet;
use std::error::Report;

use futures::future::OptionFuture;
use futures::stream::{self, StreamExt, TryStreamExt};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_telemetry::TelemetryStore;
use zirbana_telemetry::storage::{CopyFilter, Query, ReleaseFilter, Request, SeriesFilter};

use super::collection;
use super::monitoring::{Message, exchange};
use crate::DeploymentError;
use crate::operator::Operator;
use crate::plan::inventory::each;
use crate::state::Snapshot;
use crate::state::work::routes::Carrier;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, derive_more::From)]
pub(crate) enum StoreQuery {
    Copies(Query<CopyFilter>),
    Releases(Query<ReleaseFilter>),
    Series(Query<SeriesFilter>),
}

impl StoreQuery {
    pub(super) async fn answer(&self, store: &TelemetryStore) -> Result<Value, DeploymentError> {
        let now = Timestamp::now();
        Ok(match self {
            Self::Copies(query) => serde_json::to_value(store.read(query, now).await?),
            Self::Releases(query) => serde_json::to_value(store.read(query, now).await?),
            Self::Series(query) => serde_json::to_value(store.read(query, now).await?),
        }?)
    }
}

pub(crate) struct Answers<T> {
    pub pages: Vec<T>,
    pub unread: BTreeSet<Name>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn first_answer<Asked: Copy, Answer>(
    asked: impl IntoIterator<Item = Asked>,
    ask: impl AsyncFn(Asked) -> Result<Answer, DeploymentError>,
) -> Result<(Asked, Answer), Vec<(Asked, DeploymentError)>> {
    let asking = stream::iter(asked).map(Ok).try_fold(Vec::new(), async |mut failures, asked| match ask(asked).await {
        Ok(answer) => Err((asked, answer)),
        Err(error) => {
            failures.push((asked, error));
            Ok(failures)
        }
    });
    asking.await.map_or_else(Ok, Err)
}

pub(super) fn entrances<'state>(state: &'state Snapshot, process: &Address) -> impl Iterator<Item = &'state Id<{ Kind::Machine }>> + use<'state> {
    let carriers = state.publication(process).into_iter().flat_map(|publication| publication.routes.served());
    carriers.filter_map(|(carrier, _)| match carrier {
        Carrier::Entrance(machine) => Some(machine),
        Carrier::ServiceProxy(_) => None,
    })
}

impl Operator<'_> {
    pub(crate) async fn ask_stores<Q: Request>(&self, named: &Environment, state: &Snapshot, observers: &BTreeSet<&Id<{ Kind::Machine }>>, query: Q) -> Result<Answers<Q::Response>, DeploymentError>
    where StoreQuery: From<Q> {
        let shared = OptionFuture::from(collection::stores(named).next().map(|_| collection::search(named, &query))).await;
        match shared.and_then(|answer| answer.inspect_err(|error| tracing::warn!(error = %Report::new(error), "no shared store answers, so the machines are asked")).ok()) {
            Some(page) => Ok(Answers { pages: vec![page], unread: BTreeSet::new() }),
            None => self.ask_collectors(named, state, observers, &Message::Query(Box::new(query.into()))).await,
        }
    }

    async fn ask_collectors<T: DeserializeOwned>(&self, named: &Environment, state: &Snapshot, observers: &BTreeSet<&Id<{ Kind::Machine }>>, query: &Message) -> Result<Answers<T>, DeploymentError> {
        let collecting = named.hosts().filter(|machine| observers.contains(&machine.id) && state.availability(machine).retains_work());
        let asked = each(collecting, self.parallel, async |machine| (machine.id.name(), exchange(self, named, state, &machine.id, query).await));
        let (pages, failures): (Vec<_>, Vec<_>) = asked.await.into_iter().partition_map(|(machine, answer)| match answer {
            Ok(page) => Either::Left(page),
            Err(error) => Either::Right((machine.clone(), error)),
        });
        let (unread, failures): (_, Vec<_>) = failures.into_iter().unzip();
        failures.iter().for_each(|error| tracing::warn!(error = %Report::new(error), "a machine did not answer for its observations"));
        pages.first().map_or_else(|| DeploymentError::all(failures), |_| Ok(()))?;
        Ok(Answers { pages, unread })
    }
}
