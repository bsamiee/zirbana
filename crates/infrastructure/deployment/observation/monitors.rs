use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::Path;

use futures::future::OptionFuture;
use futures::stream::{self, StreamExt, TryStreamExt};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use reqwest::Client;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana::daemon::HostDuty;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_machine::Machine;
use zirbana_state::StateFailure;
use zirbana_telemetry::TelemetryStore;
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::serve::fetch;
use zirbana_telemetry::storage::{CopyFilter, Filter, Page, Query, ReleaseFilter, SeriesFilter, StoreError};

use super::collection;
use super::monitoring::{self, Message};
use crate::DeploymentError;
use crate::host::each;
use crate::host::paths::{EngineHome, Location};
use crate::machines::daemons::settings_path;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::controllers::Session;
use crate::state::work::duties::{Assignment, Duty, MonitorSettings};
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

pub(super) struct Answers<Record> {
    pub(super) records: Vec<Record>,
    pub(super) unread: BTreeSet<Name>,
}

pub(crate) struct Monitors<'run> {
    pub(super) operator: Operator<'run>,
    pub(super) state: &'run Snapshot,
}

impl<'run> Monitors<'run> {
    fn installed(&self) -> impl Iterator<Item = (&'run Id<{ Kind::Machine }>, &'run MonitorSettings)> + use<'run> {
        let state = self.state;
        self.operator.environment.hosts().filter_map(move |machine| {
            let record = state.record(&Address::from(&machine.id).child(HostDuty::Monitor.into()))?;
            let Duty { assignment: Assignment::Monitor(settings), .. } = record.work_of::<Duty>()? else { return None };
            Some((&machine.id, &**settings))
        })
    }

    fn stores(&self) -> Vec<&'run Id<{ Kind::Machine }>> {
        let stores = self.installed().filter_map(|(id, settings)| {
            let position = settings.collecting.as_ref()?.collection.stores.iter().position(|store| store.on == *id)?;
            Some((position, id))
        });
        stores.sorted().map(|(_, id)| id).collect()
    }

    pub(super) fn judges(&self) -> Vec<&'run Id<{ Kind::Machine }>> {
        let stores = self.stores();
        if stores.is_empty() { self.installed().filter(|(_, settings)| settings.alerting.is_some()).map(|(id, _)| id).min().into_iter().collect() } else { stores }
    }

    // --- [ALERTS]

    async fn connect(&self, machine: &Id<{ Kind::Machine }>) -> Result<Machine, DeploymentError> { Ok(self.operator.client(self.operator.require(machine)?, self.state).await?.into()) }

    async fn send<Answer: DeserializeOwned>(&self, machine: &Machine, message: &Message) -> Result<Answer, DeploymentError> {
        send(machine, &settings_path(&self.operator.project, HostDuty::Monitor.into_str()), message).await
    }

    pub(super) async fn ask<Answer: DeserializeOwned>(&self, machine: &Id<{ Kind::Machine }>, message: &Message) -> Result<Answer, DeploymentError> {
        self.send(&self.connect(machine).await?, message).await
    }

    pub(super) async fn ask_all<Answer: DeserializeOwned>(&self, selected: Option<&Name>, request: monitoring::Request) -> Result<(BTreeMap<Name, Answer>, Vec<DeploymentError>), DeploymentError> {
        let message = Message::from(request);
        let ask = async |id: &'run Id<{ Kind::Machine }>| self.ask::<Answer>(id, &message).await.map_err(|error| error.at(Address::from(id)));
        let asking = self.operator.run.bounded(async || {
            let stores = self.stores();
            if selected.is_none() && !stores.is_empty() {
                return Ok(match first_answer(stores, ask).await {
                    Ok((id, answer)) => (BTreeMap::from([(id.name().clone(), answer)]), Vec::new()),
                    Err(unread) => (BTreeMap::new(), unread.into_iter().map(|(_, error)| error).collect()),
                });
            }
            let is_asked = |(id, settings): &(&Id<{ Kind::Machine }>, &MonitorSettings)| selected.map_or_else(|| settings.alerting.is_some(), |chosen| id.name() == chosen);
            let candidates = self.installed().filter(is_asked).map(|(id, _)| id).collect::<Vec<_>>();
            let unmatched = || DeploymentError::Destination { name: selected.unwrap_or_else(|| self.operator.name()).to_string(), reason: "no deployed monitoring machine matches".to_owned() };
            (!candidates.is_empty()).ok_or_else(unmatched)?;
            let answers = each(candidates, self.operator.run.parallel, async |id| ask(id).await.map(|answer| (id.name().clone(), answer))).await;
            Ok(answers.into_iter().partition_result())
        });
        asking.await
    }

    pub(crate) async fn tell_leadership(&self, session: Option<Session>, current: impl AsyncFn() -> Result<(), StateFailure>) -> Vec<DeploymentError> {
        let Self { operator, state } = self;
        let is_awaited = state.declared.is_some() && !state.is_stopped() && operator.environment.monitoring.as_ref().is_some_and(|monitor| monitor.heartbeat.is_some());
        let told = each(self.judges().into_iter().filter(|id| is_awaited && !state.is_down(id.name())), operator.run.parallel, async |id| {
            let telling = async {
                let machine = self.connect(id).await?;
                current().await?;
                self.send::<()>(&machine, &Message::Leadership(session)).await
            };
            telling.await.map_err(|error: DeploymentError| error.during(format!("tell the monitor on {id} who leads")))
        });
        told.await.into_iter().filter_map(Result::err).collect()
    }

    // --- [OBSERVATIONS]

    pub(super) fn period(&self) -> Duration { collection::period(self.operator.environment) }

    pub(super) async fn query<F: Filter>(&self, observers: &BTreeSet<&Id<{ Kind::Machine }>>, query: Query<F>) -> Result<Answers<F::Record>, DeploymentError>
    where StoreQuery: From<Query<F>> {
        let Self { operator, state } = self;
        let shared = OptionFuture::from(collection::stores(operator.environment).next().map(|_| operator.search(&query))).await;
        if let Some(page) = shared.and_then(|answer| answer.inspect_err(|error| tracing::warn!(error = %Report::new(error), "no shared store answers, so the machines are asked")).ok()) {
            return Ok(Answers { records: page.records, unread: BTreeSet::new() });
        }
        let message = Message::Query(Box::new(query.into()));
        let collecting = operator.environment.hosts().filter(|machine| observers.contains(&machine.id) && state.availability(machine).retains_work());
        let asked = each(collecting, operator.run.parallel, async |machine| (machine.id.name(), self.ask::<Page<F::Record>>(&machine.id, &message).await)).await;
        let (pages, failures): (Vec<_>, Vec<_>) = asked.into_iter().partition_map(|(machine, answer)| match answer {
            Ok(page) => Either::Left(page.records),
            Err(error) => Either::Right((machine.clone(), error)),
        });
        let (unread, failures): (_, Vec<_>) = failures.into_iter().unzip();
        failures.iter().for_each(|error| tracing::warn!(error = %Report::new(error), "a machine did not answer for its observations"));
        pages.first().map_or_else(|| DeploymentError::all(failures), |_| Ok(()))?;
        Ok(Answers { records: pages.into_iter().flatten().collect(), unread })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(crate) fn monitors<'run>(&'run self, state: &'run Snapshot) -> Monitors<'run> { Monitors { operator: self.with_environment(state.declared.as_deref().unwrap_or(self.environment)), state } }

    pub(crate) async fn search<F: Filter>(&self, query: &Query<F>) -> Result<Page<F::Record>, DeploymentError> {
        let client = Client::new();
        let asked = first_answer(collection::stores(self.environment), async |store| {
            let answer = fetch(&client, store.endpoint.as_ref(), query, Limits::default()).await;
            answer.map_err(|source| DeploymentError::from(source).during(format!("query the observations of {} on {}", self.environment.id, store.on)))
        });
        asked.await.map(|(_, answer)| answer).or_else(|failures| {
            DeploymentError::all(failures.into_iter().map(|(_, error)| error))?;
            Err(StoreError::Query(format!("{} declares no shared observation store", self.environment.id)).into())
        })
    }
}

impl Snapshot {
    pub(super) fn entrances_to(&self, process: &Address) -> impl Iterator<Item = &Id<{ Kind::Machine }>> + use<'_> {
        let carriers = self.publication(process).into_iter().flat_map(|publication| publication.routes.serving.keys());
        carriers.filter_map(|carrier| match carrier {
            Carrier::Entrance(machine) => Some(machine),
            Carrier::ServiceProxy(_) => None,
        })
    }
}

pub(super) async fn send<Answer: DeserializeOwned>(machine: &Machine, settings: &Path, message: &Message) -> Result<Answer, DeploymentError> {
    let engine = EngineHome::System.path(Location::CurrentEngine);
    let answer = machine.root().open([engine.as_os_str(), "internal".as_ref(), "alert-request".as_ref(), settings.as_os_str()]).await?.success(serde_json::to_vec(message)?.as_slice()).await?;
    Ok(zirbana::decoding::read(&answer)?)
}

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
