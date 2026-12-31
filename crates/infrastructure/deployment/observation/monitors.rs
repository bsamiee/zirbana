use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use reqwest::Client;
use serde::de::DeserializeOwned;
use zirbana::daemon::HostDuty;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_docker::Project;
use zirbana_machine::Machine;
use zirbana_state::StateFailure;
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::serve::fetch;
use zirbana_telemetry::storage::{Filter, Page, Query, StoreError};

use super::collection;
use super::monitoring::{self, Message};
use crate::DeploymentError;
use crate::host::paths::{EngineHome, Location};
use crate::host::{each, first_success};
use crate::machines::daemons::settings_path;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::controllers::Session;
use crate::state::work::duties::{Assignment, Duty, MonitorSettings};
use crate::state::work::routes::Carrier;

// --- [TYPES] ---------------------------------------------------------------------------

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

    pub(super) async fn ask<Answer: DeserializeOwned>(&self, machine: &Id<{ Kind::Machine }>, message: &Message) -> Result<Answer, DeploymentError> {
        send(&self.connect(machine).await?, &self.operator.project, message).await
    }

    pub(super) async fn ask_all<Answer: DeserializeOwned>(&self, selected: Option<&Name>, request: monitoring::Request) -> Result<(BTreeMap<Name, Answer>, Vec<DeploymentError>), DeploymentError> {
        let (message, stores) = (Message::from(request), self.stores());
        let is_asked = |(id, settings): &(&Id<{ Kind::Machine }>, &MonitorSettings)| selected.map_or_else(|| settings.alerting.is_some(), |chosen| id.name() == chosen);
        let alone = self.installed().filter(is_asked).map(|(id, _)| vec![id]);
        let instead = Some(stores).filter(|stores| selected.is_none() && !stores.is_empty()).map(|stores| vec![stores]);
        let asked = instead.unwrap_or_else(|| alone.collect());
        asked.first().ok_or_else(|| DeploymentError::refused(selected.unwrap_or_else(|| self.operator.name()), "no deployed monitoring machine matches"))?;
        let ask = async |id: &Id<{ Kind::Machine }>| self.ask::<Answer>(id, &message).await.map(|answer| (id.name().clone(), answer)).map_err(|error| error.at(id));
        let asking = async || Ok::<_, DeploymentError>(each(asked, self.operator.run.parallel, async |alike| first_success(alike, &ask).await).await);
        let (answers, unread): (Vec<_>, Vec<_>) = self.operator.run.bounded(asking).await?.into_iter().partition_result();
        Ok((answers.into_iter().flatten().collect(), unread))
    }

    pub(crate) async fn tell_leadership(&self, session: Option<Session>, current: impl AsyncFn() -> Result<(), StateFailure>) -> Vec<DeploymentError> {
        let Self { operator, state } = self;
        let is_awaited = state.declared.is_some() && !state.is_stopped() && operator.environment.monitoring.as_ref().is_some_and(|monitor| monitor.heartbeat.is_some());
        let told = each(self.judges().into_iter().filter(|id| is_awaited && !state.target(id.name()).is_down()), operator.run.parallel, async |id| {
            let telling = async {
                let machine = self.connect(id).await?;
                current().await?;
                send::<()>(&machine, &operator.project, &Message::Leadership(session)).await
            };
            telling.await.map_err(|error: DeploymentError| error.during(format!("tell the monitor on {id} who leads")))
        });
        told.await.into_iter().filter_map(Result::err).collect()
    }

    // --- [OBSERVATIONS]

    pub(super) fn period(&self) -> Duration { collection::period(self.operator.environment) }

    pub(super) async fn query<F: Filter<Record: DeserializeOwned>>(
        &self,
        observers: &BTreeSet<&Id<{ Kind::Machine }>>,
        query: Query<F>,
    ) -> Result<(Vec<F::Record>, Vec<DeploymentError>), DeploymentError> {
        let Self { operator, state } = self;
        match fetch(&Client::new(), collection::stores(operator.environment).map(|store| store.endpoint.as_ref()), &query, Limits::default()).await {
            Ok(page) => return Ok((page.records, Vec::new())),
            Err(StoreError::Unanswered(stores)) if stores.is_empty() => (),
            Err(error) => tracing::warn!(%error, "the machines are asked in place of a shared store"),
        }
        let message = Message::Query(query.filter.kind(), serde_json::to_value(&query)?);
        let collecting = operator.environment.hosts().filter(|machine| observers.contains(&machine.id) && state.target(*machine).retains_work());
        let asked = each(collecting, operator.run.parallel, async |machine| self.ask::<Page<F::Record>>(&machine.id, &message).await).await;
        let (pages, unread): (Vec<_>, Vec<_>) = asked.into_iter().partition_result();
        unread.iter().for_each(|error| tracing::warn!(%error, "a machine did not answer for its observations"));
        pages.first().map_or_else(|| DeploymentError::all(unread.iter().cloned()), |_| Ok(()))?;
        Ok((pages.into_iter().flat_map(|page| page.records).collect(), unread))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(crate) fn monitors<'run>(&'run self, state: &'run Snapshot) -> Monitors<'run> { Monitors { operator: self.with_environment(state.declared.as_deref().unwrap_or(self.environment)), state } }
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

pub(super) async fn send<Answer: DeserializeOwned>(machine: &Machine, project: &Project, message: &Message) -> Result<Answer, DeploymentError> {
    let (engine, settings) = (EngineHome::System.path(Location::CurrentEngine), settings_path(project, HostDuty::Monitor));
    let answer = machine.root().open([engine.as_os_str(), "internal".as_ref(), "alert-request".as_ref(), settings.as_os_str()]).await?.success(serde_json::to_vec(message)?.as_slice()).await?;
    Ok(zirbana::decoding::read(&answer)?)
}
