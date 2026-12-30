use core::future::pending;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::join_all;
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use sqlx::postgres::PgConnectOptions;
use url::Host;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::{daemon::HostDuty, names::Name};
use zirbana_docker::Project;
use zirbana_jobs::JobsError;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::postgres::{OutboxRelay, RunningRelay};
use zirbana_machine::Machine;
use zirbana_placement::connection::{DatabaseEndpoint, Endpoint};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{Hosting, Instance, ServicePlacement, Share};
use zirbana_placement::{IssuedValue, PlanError};
use zirbana_postgres::connection::{Connection, Tls};
use zirbana_postgres::installation::{LOCK_TIMEOUT, PORT};
use zirbana_provisioning::outputs::Exposed;
use zirbana_reachability::paths::{Caller, Namespace, Path, Reach};
use zirbana_service_manager::supervision::Restart;
use zirbana_service_manager::{Service, Trigger};

use super::exchange::MessageExchange;
use super::failed;
use crate::DeploymentError;
use crate::changes::machine_address;
use crate::continuity::recovery;
use crate::host::Run;
use crate::host::duty::{Duty, Output};
use crate::host::paths::{EngineHome, Location};
use crate::machines::daemons::unit_place;
use crate::network::connectivity::{Connectivity, Probe, select};
use crate::plan::notes::Note;
use crate::state::record::Record;
use crate::state::work::continuity::Database;
use crate::state::work::servers::{HostedServer, PublicEndpoint};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Deserialize, Serialize)]
struct Login {
    database: Database,
    host: Host<String>,
    port: NonZero<u16>,
    tls: Tls,
    user: String,
    #[serde_as(serialize_as = "Exposed")]
    password: SecretString,
}

impl Login {
    fn new(database: &Database, record: &Record, DatabaseEndpoint { host, port, tls, pool: _ }: DatabaseEndpoint) -> Result<Self, DeploymentError> {
        let login = record.instances.get(&database.instance).and_then(|instance| instance.login(&engine_role(&database.name, EngineRole::Mover)));
        let (user, password) = login.ok_or_else(|| PlanError::unissued(Segment::Instance(database.instance.0.clone()).into(), IssuedValue::Login))?;
        Ok(Self { database: database.clone(), host, port, tls, user: user.to_owned(), password: password.clone() })
    }

    fn renew(&mut self, instances: &BTreeSet<&Name>, record: &Record) -> Option<()> {
        let instance = instances.get::<Name>(&self.database.instance)?;
        let (user, password) = record.instances.get(*instance)?.login(&engine_role(&self.database.name, EngineRole::Mover))?;
        (self.user, self.password) = (user.to_owned(), password.clone());
        Some(())
    }

    fn options(&self) -> Result<PgConnectOptions, DeploymentError> {
        let Self { database, host, port, tls, user, password } = self;
        let options = Connection { host, port: *port, tls, user, password, database: &database.name, .. }.maintenance_options(LOCK_TIMEOUT)?;
        Ok(options.options([("role", engine_role(&database.name, EngineRole::Mover))]))
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Relay {
    sources: BTreeSet<Database>,
    logins: Vec<Login>,
}

impl Relay {
    pub(crate) fn new(
        relayed: &BTreeMap<&Database, BTreeSet<&Database>>,
        record: &Record,
        endpoint: impl Fn(&Name) -> Result<DatabaseEndpoint, DeploymentError>,
    ) -> Result<Option<Self>, DeploymentError> {
        let reached = relayed.iter().flat_map(|(source, destinations)| destinations.iter().chain([source])).copied().collect::<BTreeSet<_>>();
        let logins = DeploymentError::collected(reached.into_iter().map(|database| Login::new(database, record, endpoint(&database.instance)?)))?;
        Ok((!relayed.is_empty()).then(|| Self { sources: relayed.keys().map(|&source| source.clone()).collect(), logins }))
    }

    pub(crate) fn replace_credentials(mut self, instances: &BTreeSet<&Name>, record: &Record) -> Option<Self> {
        let replaced = self.logins.iter_mut().filter_map(|login| login.renew(instances, record)).count();
        (replaced != 0).then_some(self)
    }

    pub(crate) fn service(&self, project: &Project, version: &str) -> Result<Service, DeploymentError> {
        let unit = self.unit(unit_place(project, HostDuty::OutboxRelay), &EngineHome::System.path(Location::Engine { version }))?;
        let environment = [("ZIRBANA_LOG", "warn")].map(|(name, value)| (name.to_owned(), value.to_owned())).into();
        Ok(Service { trigger: Trigger::Continuous { restart: Restart::Always, .. }, environment, ..unit })
    }

    pub(crate) fn start(&self) -> Result<Vec<RunningRelay>, DeploymentError> {
        let reached = self.logins.iter().map(|login| Ok((&login.database, login.options()?))).collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
        let relays = reached.iter().filter(|(source, _)| self.sources.contains(**source)).map(|(source, options)| {
            let destinations = reached.iter().filter(|(destination, _)| *destination != source);
            destinations
                .fold(OutboxRelay::new(options.clone(), Schema::default()), |relay, (destination, options)| relay.with_destination(destination.to_string(), options.clone(), Schema::default()))
                .spawn()
        });
        Ok(relays.collect())
    }
}

// --- [HOSTS]

pub(crate) struct RelayHost<'run> {
    pub(crate) exchange: &'run MessageExchange,
    pub(crate) connectivity: &'run Connectivity<'run>,
    pub(crate) machine: &'run Id<{ Kind::Machine }>,
}

impl<'run> RelayHost<'run> {
    pub(crate) fn caller(&self) -> Address { machine_address(self.machine.name(), Some(HostDuty::OutboxRelay.into())) }

    pub(crate) fn planned(&self) -> Result<Option<Relay>, DeploymentError> {
        let relayed = self.relayed()?;
        let (selected, failures): (BTreeMap<_, _>, BTreeMap<_, _>) = self.candidates(&relayed).into_iter().partition_map(|(server, paths)| match paths {
            Ok(paths) => Either::Left((server.clone(), self.expected(server, &paths))),
            Err(failure) => Either::Right((server, failure)),
        });
        self.relay(&relayed, &selected, failures)
    }

    pub(crate) async fn selected(&self, machine: &Machine) -> Result<(Option<Relay>, BTreeMap<Address, Path<Address>>), DeploymentError> {
        let (relayed, host, services) = (self.relayed()?, Address::from(self.machine), &self.connectivity.state.services);
        let probe = Probe::Host(machine);
        let selecting = self.candidates(&relayed).into_iter().map(async |(server, paths)| {
            let selected = async {
                let paths = paths?;
                if self.is_away(server) {
                    return Ok::<_, DeploymentError>(BTreeMap::from([(server.clone(), self.expected(server, &paths))]));
                }
                Ok(select(&host, &probe, BTreeMap::from([(server.clone(), paths)])).await?)
            };
            selected.await.map_err(|failure| (server, failure))
        });
        let (selected, failures): (Vec<_>, BTreeMap<_, _>) = join_all(selecting).await.into_iter().partition_result();
        let selected = selected.into_iter().flatten().collect::<BTreeMap<_, _>>();
        let relay = self.relay(&relayed, &selected, failures)?;
        let given = selected.into_iter().filter(|(_, path)| path.route.reach() != Reach::Machine).map(|(server, path)| (services.address(&server), path));
        Ok((relay, given.collect()))
    }

    pub(crate) fn undelivered(&self) -> Vec<Note> {
        let Ok(relayed) = self.relayed() else { return Vec::new() };
        let unreached = self.candidates(&relayed).into_iter().filter_map(|(server, paths)| Some((server, Report::new(paths.err()?).to_string()))).collect::<BTreeMap<_, _>>();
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
        self.exchange.relayed(is_here, &recovery::unrelayed(self.connectivity.state))
    }

    fn holds(&self, server: &Name) -> bool { self.connectivity.state.writer(server).is_ok_and(|held| held.machine == Some(self.machine)) }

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

    fn is_away(&self, server: &Name) -> bool {
        let state = self.connectivity.state;
        state.services.members(server).filter_map(|member| member.machine).all(|machine| !state.retains_work(machine.name()))
    }

    // --- [PATHS]

    fn candidates(&self, relayed: &BTreeMap<&'run Database, BTreeSet<&'run Database>>) -> BTreeMap<&'run Name, Result<NEVec<Path<Address>>, DeploymentError>> {
        let host = Address::from(self.machine);
        let caller = Caller { host: &host, namespace: Namespace::Host, project: &self.connectivity.own };
        let sources = relayed.keys().map(|source| &source.instance.0).collect::<BTreeSet<_>>();
        let is_own = |server: &Name| sources.contains(server) || self.declared(server).is_none() && self.holds(server);
        let others = relayed.values().flatten().map(|destination| &destination.instance.0).filter(|server| !is_own(server) && !self.is_hosted(server)).collect::<BTreeSet<_>>();
        let paths = |server: &Name| match self.declared(server) {
            Some(instance) => self.connectivity.paths(&caller, instance),
            None => self.recorded(server).cloned().map(NEVec::new).ok_or_else(|| unissued(&self.connectivity.state.services, server)),
        };
        others.into_iter().map(|server| (server, paths(server))).collect()
    }

    fn recorded(&self, server: &Name) -> Option<&'run Path<Address>> {
        let state = self.connectivity.state;
        state.paths.get(&self.caller())?.latest(&self.machine.into(), &state.services.address(server))
    }

    fn supplied(&self, server: &Name) -> Result<DatabaseEndpoint, DeploymentError> {
        let Connectivity { state, environment, .. } = self.connectivity;
        let address = state.services.address(server).child(Segment::Runtime);
        let serving = state.outputs::<HostedServer>(&address).and_then(|outputs| outputs.details.endpoint.clone());
        let admitted = serving.filter(|_| state.admits(environment, &address, &self.machine.into()));
        let PublicEndpoint { host, port, tls } = admitted.ok_or_else(|| unissued(&state.services, server))?;
        Ok(DatabaseEndpoint { host, port, tls, pool: None })
    }

    fn expected(&self, server: &Name, paths: &NEVec<Path<Address>>) -> Path<Address> {
        let (first, _) = paths.split_first();
        let recorded = self.recorded(server).filter(|recorded| recorded.can_replace(first) && paths.iter().any(|path| path == *recorded));
        recorded.unwrap_or(first).clone()
    }

    fn relay(
        &self,
        relayed: &BTreeMap<&'run Database, BTreeSet<&'run Database>>,
        selected: &BTreeMap<Name, Path<Address>>,
        failures: BTreeMap<&'run Name, DeploymentError>,
    ) -> Result<Option<Relay>, DeploymentError> {
        let services = &self.connectivity.state.services;
        let sends_to =
            |server: &Name| relayed.iter().any(|(source, destinations)| destinations.iter().any(|destination| destination.instance.0 == *server && self.exchange.sends(source, destination)));
        let unreached = failures.keys().copied().collect::<BTreeSet<_>>();
        DeploymentError::all(failures.into_iter().filter(|(server, _)| sends_to(server)).map(|(_, failure)| failure))?;
        let relayed = relayed.iter().map(|(&source, destinations)| (source, destinations.iter().copied().filter(|destination| !unreached.contains(&destination.instance.0)).collect()));
        Relay::new(&relayed.collect(), services, |server| match selected.get(server) {
            Some(path) => match Endpoint::new(ServiceKind::Resource(ResourceKind::Postgres), &path.endpoints) {
                Some(Endpoint::Database(endpoint)) => Ok(endpoint),
                Some(_) | None => Err(unissued(services, server)),
            },
            None if self.is_hosted(server) => self.supplied(server),
            None => loopback(services, server, Some(self.machine.name())),
        })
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn loopback(record: &Record, server: &Name, machine: Option<&Name>) -> Result<DatabaseEndpoint, DeploymentError> {
    let member = record.member(server, machine).map_err(|_| unissued(record, server))?;
    Ok(DatabaseEndpoint { host: Host::Ipv4(Ipv4Addr::LOCALHOST), port: member.port(PORT)?, tls: Tls::Disabled, pool: None })
}

fn unissued(record: &Record, server: &Name) -> DeploymentError { PlanError::unissued(record.address(server), IssuedValue::Endpoint).into() }

pub(crate) async fn finish<T>(relays: Vec<RunningRelay>, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let left = join_all(relays.into_iter().map(RunningRelay::close)).await.into_iter().flatten();
    let failures = left.filter(|(_, source)| !matches!(source, JobsError::UnknownDestination { .. })).map(|(database, source)| failed(&database, source));
    DeploymentError::cleaned(result, DeploymentError::all(failures))
}
