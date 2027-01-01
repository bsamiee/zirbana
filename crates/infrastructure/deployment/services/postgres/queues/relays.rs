use core::future::pending;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use sqlx::postgres::PgConnectOptions;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::{daemon::HostDuty, names::Name};
use zirbana_docker::Project;
use zirbana_jobs::JobsError;
use zirbana_jobs::postgres::OutboxRelay;
use zirbana_machine::Machine;
use zirbana_placement::connection::{DatabaseEndpoint, Endpoint};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{Hosting, Instance, ServicePlacement, Share};
use zirbana_placement::{IssuedValue, PlanError};
use zirbana_postgres::connection::Connection;
use zirbana_postgres::installation::LOCK_TIMEOUT;
use zirbana_reachability::networks::Reach;
use zirbana_reachability::paths::{Namespace, Path};
use zirbana_service_manager::Service;

use super::{MessageExchange, failed};
use crate::DeploymentError;
use crate::host::Run;
use crate::host::duty::{Duty, Output};
use crate::machines::daemons::UnitName;
use crate::network::connectivity::{Connectivity, Probe};
use crate::notes::Note;
use crate::state::logins::PasswordLogin;
use crate::state::record::Record;
use crate::state::work::continuity::Database;
use crate::state::work::steps::StepKind;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
pub(crate) struct Relay {
    sources: BTreeSet<Database>,
    logins: Vec<Access>,
}

impl Relay {
    fn new(relayed: &BTreeMap<&Database, BTreeSet<&Database>>, record: &Record, endpoint: impl Fn(&Name) -> Result<DatabaseEndpoint, DeploymentError>) -> Result<Self, DeploymentError> {
        let reached = relayed.iter().flat_map(|(source, destinations)| destinations.iter().chain([source])).copied().collect::<BTreeSet<_>>();
        let logins = reached.into_iter().map(|database| {
            let (server, mover) = (&database.instance, engine_role(&database.name, EngineRole::Mover));
            let (endpoint, login) = (endpoint(server)?, record.instances.get(server).and_then(|held| held.login(&mover)));
            let login = login.cloned().ok_or_else(|| PlanError::unissued(record.address(server), IssuedValue::Login))?;
            Ok::<_, DeploymentError>(Access { database: database.clone(), endpoint: DatabaseEndpoint { pool: None, ..endpoint }, login })
        });
        Ok(Self { sources: relayed.keys().map(|&source| source.clone()).collect(), logins: DeploymentError::collected(logins)? })
    }

    pub(crate) fn local(exchange: &MessageExchange, restoring: &BTreeSet<Database>, record: &Record) -> Result<Vec<OutboxRelay>, DeploymentError> {
        Self::new(&exchange.relayed(|_| true, restoring)?, record, |server| loopback(record, server, None))?.start()
    }

    pub(crate) fn service(&self, project: &Project, version: &str) -> Result<Service, DeploymentError> { UnitName::from(HostDuty::OutboxRelay).continuous(self, project, version) }

    fn start(&self) -> Result<Vec<OutboxRelay>, DeploymentError> {
        let reached = self.logins.iter().map(|login| Ok((&login.database, login.options()?))).collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
        let relays = reached.iter().filter(|(source, _)| self.sources.contains(**source)).map(|(source, options)| {
            let destinations = reached.iter().filter(|(destination, _)| *destination != source);
            OutboxRelay::spawn(options.clone().into(), destinations.map(|(destination, options)| (destination.to_string(), options.clone().into())))
        });
        Ok(relays.collect())
    }
}

impl Duty for Relay {
    const NAME: &'static str = HostDuty::OutboxRelay.into_str();

    async fn perform(self, run: &Run, _: &mut Output<'_>) -> Result<(), DeploymentError> {
        let relays = self.start()?;
        let result = run.serve(async || pending().await).await;
        finish(relays, result).await
    }
}

pub(crate) struct RelayHost<'run> {
    pub(crate) exchange: &'run MessageExchange,
    pub(crate) connectivity: &'run Connectivity<'run>,
    pub(crate) machine: &'run Id<{ Kind::Machine }>,
}

impl<'run> RelayHost<'run> {
    pub(crate) fn caller(&self) -> Address { Address::from(StepKind::Machine(self.machine.name())).child(HostDuty::OutboxRelay.into()) }

    pub(crate) async fn relay(&self, probing: Option<&Machine>) -> Result<(Option<Relay>, BTreeMap<Address, Path<Address>>), DeploymentError> {
        let (relayed, state, host) = (self.relayed()?, self.connectivity.state, Address::from(self.machine));
        let selecting = self.candidates(&relayed).into_iter().map(async |(server, paths)| {
            let selected = async {
                let paths = paths?;
                let is_away = || state.services.members(server).filter_map(|member| member.machine).all(|machine| !state.target(machine.name()).retains_work());
                if let Some(machine) = probing.filter(|_| !is_away()) {
                    return Probe::Host(machine).select(&host, BTreeMap::from([(server.clone(), paths)])).await;
                }
                let (first, _) = paths.split_first();
                let recorded = self.recorded(server).filter(|recorded| recorded.can_replace(first) && paths.iter().any(|path| path == *recorded));
                Ok(BTreeMap::from([(server.clone(), recorded.unwrap_or(first).clone())]))
            };
            selected.await.map_err(|failure| (server, failure))
        });
        let (selected, failures): (Vec<_>, BTreeMap<_, _>) = join_all(selecting).await.into_iter().partition_result();
        let (selected, unreached) = (selected.into_iter().flatten().collect::<BTreeMap<_, _>>(), failures.keys().copied().collect::<BTreeSet<_>>());
        let is_sent_to =
            |server: &Name| relayed.iter().any(|(source, destinations)| destinations.iter().any(|destination| destination.instance.0 == *server && self.exchange.sends(source, destination)));
        DeploymentError::all(failures.into_iter().filter(|(server, _)| is_sent_to(server)).map(|(_, failure)| failure))?;
        let reached = relayed.iter().map(|(&source, destinations)| (source, destinations.iter().copied().filter(|destination| !unreached.contains(&destination.instance.0)).collect()));
        let relay = Relay::new(&reached.collect(), &state.services, |server| match selected.get(server) {
            None if !self.is_hosted(server) => loopback(&state.services, server, Some(self.machine.name())),
            path => {
                let is_admitted = || state.admits(self.connectivity.environment, &state.services.address(server).child(Segment::Runtime), &host);
                let supplied = || state.hosted_endpoint(server).filter(|_| is_admitted()).cloned();
                let endpoint = path.map_or_else(supplied, |path| Endpoint::new(ServiceKind::Resource(ResourceKind::Postgres), &path.endpoints)?.try_as_database());
                endpoint.ok_or_else(|| unissued(&state.services, server))
            }
        })?;
        let given = selected.into_iter().filter(|(_, path)| path.route.reach() != Reach::Machine).map(|(server, path)| (state.services.address(&server), path));
        Ok(((!relay.sources.is_empty()).then_some(relay), given.collect()))
    }

    pub(crate) fn undelivered(&self) -> Vec<Note> {
        let Ok(relayed) = self.relayed() else { return Vec::new() };
        let unreached = self.candidates(&relayed).into_iter().filter_map(|(server, paths)| Some((server, paths.err()?.to_string()))).collect::<BTreeMap<_, _>>();
        let withdrawn = relayed.iter().flat_map(|(&sender, receivers)| receivers.iter().map(move |&receiver| (sender, receiver))).filter(|(sender, receiver)| !self.exchange.sends(sender, receiver));
        let withdrawn = withdrawn.filter_map(|(sender, receiver)| {
            let reason = unreached.get(&receiver.instance.0)?.clone();
            Some(Note::UndeliveredMessages { sender: sender.clone(), receiver: receiver.clone(), reason })
        });
        withdrawn.collect()
    }

    // --- [SERVERS]

    fn relayed(&self) -> Result<BTreeMap<&'run Database, BTreeSet<&'run Database>>, DeploymentError> {
        let is_here = |database: &Database| match &database.instance.0 {
            server if self.is_hosted(server) => self.passes_on(database),
            server => self.holds(server) || self.declared(server).is_some_and(|instance| self.connectivity.state.is_written_on(instance, self.machine)),
        };
        self.exchange.relayed(is_here, &self.connectivity.state.unrelayed())
    }

    fn holds(&self, server: &Name) -> bool { self.connectivity.state.writes_on(server, Some(self.machine.name())) }
    fn declared(&self, server: &Name) -> Option<&'run Instance<Hosting>> { self.connectivity.placement.resources.instances.iter().find(|instance| instance.name() == server) }
    fn is_hosted(&self, server: &Name) -> bool { self.connectivity.state.is_hosted(server) || self.declared(server).is_some_and(|instance| instance.hosting.provider().is_some()) }

    fn passes_on(&self, database: &Database) -> bool {
        let Connectivity { placement, .. } = self.connectivity;
        let share = self.declared(&database.instance).and_then(|instance| instance.shares.iter().find(|share| share.native_name == database.name));
        share.is_some_and(|Share { owner, .. }| match placement.relays.get(owner) {
            Some(on) => on.contains(self.machine),
            None => owner.parent().is_some_and(|app| placement.runs_on(self.machine).any(|(run, _)| Address::from(&run.process.app) == app)),
        })
    }

    // --- [PATHS]

    fn candidates(&self, relayed: &BTreeMap<&'run Database, BTreeSet<&'run Database>>) -> BTreeMap<&'run Name, Result<NEVec<Path<Address>>, DeploymentError>> {
        let from = NEVec::new(self.connectivity.caller(self.machine.into(), Namespace::Host));
        let sources = relayed.keys().map(|source| &source.instance.0).collect::<BTreeSet<_>>();
        let is_own = |server: &Name| sources.contains(server) || self.declared(server).is_none() && self.holds(server);
        let others = relayed.values().flatten().map(|destination| &destination.instance.0).filter(|server| !is_own(server) && !self.is_hosted(server)).collect::<BTreeSet<_>>();
        let paths = |server: &Name| match self.declared(server) {
            Some(instance) => self.connectivity.paths(&from, instance),
            None => self.recorded(server).cloned().map(NEVec::new).ok_or_else(|| unissued(&self.connectivity.state.services, server)),
        };
        others.into_iter().map(|server| (server, paths(server))).collect()
    }

    fn recorded(&self, server: &Name) -> Option<&'run Path<Address>> {
        let state = self.connectivity.state;
        state.paths.get(&self.caller())?.latest(&self.machine.into(), &state.services.address(server))
    }
}

#[derive(Deserialize, Serialize)]
struct Access {
    database: Database,
    endpoint: DatabaseEndpoint,
    login: PasswordLogin,
}

impl Access {
    fn options(&self) -> Result<PgConnectOptions, DeploymentError> {
        let Self { database, endpoint: DatabaseEndpoint { host, port, tls, .. }, login: PasswordLogin { user, password } } = self;
        let options = Connection { host, port: *port, tls, user, password, database: &database.name, .. }.maintenance_options(LOCK_TIMEOUT)?;
        Ok(options.options([("role", engine_role(&database.name, EngineRole::Mover))]))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn loopback(record: &Record, server: &Name, machine: Option<&Name>) -> Result<DatabaseEndpoint, DeploymentError> { record.member(server, machine).map_err(|_| unissued(record, server))?.loopback() }

pub(crate) async fn finish<T>(relays: Vec<OutboxRelay>, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let left = join_all(relays.into_iter().map(OutboxRelay::close)).await.into_iter().flatten();
    let failures = left.filter(|(_, source)| !matches!(source, JobsError::UnknownDestination { .. })).map(|(database, source)| failed(&database, source));
    DeploymentError::cleaned(result, DeploymentError::all(failures))
}

fn unissued(record: &Record, server: &Name) -> DeploymentError { PlanError::unissued(record.address(server), IssuedValue::Endpoint).into() }
