use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use futures::{
    future::OptionFuture,
    stream::{self, StreamExt},
};
use jiff::Timestamp;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use url::Url;
use uuid::Uuid;
use zirbana::daemon::MONITOR;
use zirbana::environment::Environment;
use zirbana::machine::Reach;
use zirbana::monitoring::{DefaultAlert, Objective};
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana::route::{Addressed, Target};
use zirbana::telemetry::Alert;
use zirbana_machine::{Machine, commands::Privilege};
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::alerts::AlertIdentity;
use zirbana_monitoring::storage::DeliveryStatus;
use zirbana_monitoring::storage::lifecycle::{Evaluation, EvaluationPage, Occurrence, Silence};
use zirbana_placement::placement::Placement;
use zirbana_service_manager::supervision::{Restart, Scope, Start};
use zirbana_service_manager::{Service, ServiceId};

use self::{heartbeat::Health, notifications::ReceiverSettings};
use crate::DeploymentError;
use crate::host::Run;
use crate::host::paths::{EngineHome, Location};
use crate::machines::bootstrap::engine_path;
use crate::machines::daemons::service_prefix;
use crate::observation::collection;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::worker::{Duty, VARIABLE, settings_path, settings_revision, write_settings};

// --- [MODULES] -------------------------------------------------------------------------

mod continuity;
mod evaluation;
mod heartbeat;
pub(crate) mod notifications;

pub(crate) use continuity::{archives, controller, dead_letters, drift, share, transfer};
pub(crate) use heartbeat::{Membership, heartbeat_prerequisite, moved, require_controller};

// --- [VALUES] --------------------------------------------------------------------------

const NOTIFY_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_RETENTION: Duration = Duration::from_hours(90 * 24);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct Settings {
    namespace: Name,
    environment: Name,
    machine: Name,
    database: PathBuf,
    collection: Option<Measurements>,
    period: Duration,
    retain: Duration,
    disabled: BTreeSet<DefaultAlert>,
    rules: Vec<Alert>,
    receivers: Vec<ReceiverSettings>,
    routes: Vec<Route>,
    objectives: Vec<Objective>,
    health: Option<Health>,
}

#[derive(Serialize, Deserialize)]
struct Measurements {
    database: PathBuf,
    hosts: BTreeSet<String>,
    scrapes: BTreeSet<String>,
}

#[derive(Serialize, Deserialize)]
struct Route {
    endpoint: Url,
    target: Target,
}

pub(crate) struct Unit {
    path: PathBuf,
    contents: Vec<u8>,
    controllers: Option<(zirbana_state::Environment, zirbana_state::Holder)>,
    pub(crate) service: Service,
}

impl Unit {
    pub(crate) async fn write(self, machine: &Machine) -> Result<Service, DeploymentError> {
        let enrolled = self.controllers.map(async |(main, holder)| {
            crate::controller::observe_enrollment(&main, &holder, async |enrollment, reader| Membership::Set(enrollment).write(machine, &self.path, main.lease, reader.require_current()).await).await
        });
        OptionFuture::from(enrolled).await.transpose()?;
        write_settings(machine, &self.path, &self.contents).await?;
        Ok(self.service)
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Message {
    List { active: bool, since: Option<Timestamp>, limit: NonZero<u32> },
    Silence { definition: String, rule: Option<String>, subject: BTreeMap<String, String>, until: Timestamp, reason: Option<String> },
    Acknowledge { occurrence: String },
    Observe { definition: String, evaluation: Evaluation, through: Timestamp },
    ObservePage { definition: String, rule: String, page: EvaluationPage, through: Timestamp, pending: Vec<AlertIdentity> },
    Membership { expected: Option<Uuid>, next: heartbeat::Leadership },
    ControllerHealth { enrollment: Uuid, through: Timestamp, healthy: bool },
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct History {
    pub alerts: Vec<Occurrence>,
    pub deliveries: Vec<DeliveryStatus>,
    pub silences: Vec<Silence>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) const fn enabled(named: &Environment) -> bool { collection::requested(named) || !named.objectives.is_empty() }

pub(crate) fn requirements(named: &Environment, secrets: &crate::accounts::Secrets) -> impl Iterator<Item = DeploymentError> {
    let defaults = (enabled(named) && central(named).is_none()).then(|| DeploymentError::Destination { name: named.id.to_string(), reason: "monitoring needs a deployed machine".to_owned() });
    let objectives = named.objectives.iter().filter_map(|held| {
        let target = zirbana_monitoring::probes::Target::try_from(held.endpoint.clone()).map_err(DeploymentError::from);
        target.and_then(|_| evaluation::objective(held)).err().map(|error| error.during(format!("configure objective {}", held.name)))
    });
    let alerts = named.alerts.iter().filter_map(|held| held.rule.as_ref().parse::<zirbana_monitoring::alerts::ThresholdRule>().err().map(DeploymentError::from));
    let receivers = named
        .alert_receivers()
        .filter(move |receiver| receiver.variables().all(|name| secrets.names.contains_key(name.as_ref())))
        .filter_map(move |receiver| ReceiverSettings::resolve(receiver, secrets, NOTIFY_TIMEOUT).and_then(|held| held.destination().map(drop)).err());
    defaults.into_iter().chain(objectives).chain(alerts).chain(receivers)
}

pub(crate) fn machines(named: &Environment) -> impl Iterator<Item = &Id<{ Kind::Machine }>> { named.machines.iter().filter(|machine| machine.reach() != Reach::Priced).map(|machine| &machine.id) }

fn central(named: &Environment) -> Option<&Id<{ Kind::Machine }>> {
    named.monitoring.as_ref().and_then(|monitor| monitor.on.as_ref()).or_else(|| named.collection.as_ref()?.store.as_ref().map(|store| &store.on)).or_else(|| machines(named).min())
}

fn observer<'named>(named: &'named Environment, gateway: Option<&Id<{ Kind::Machine }>>) -> Option<&'named Id<{ Kind::Machine }>> {
    named
        .monitoring
        .as_ref()
        .and_then(|settings| settings.probe_from.as_ref())
        .filter(|held| Some(*held) != gateway)
        .or_else(|| machines(named).filter(|candidate| Some(*candidate) != gateway).min())
        .or_else(|| central(named))
}

fn evaluates_metrics(named: &Environment, id: &Id<{ Kind::Machine }>) -> bool {
    collection::requested(named) && named.collection.as_ref().and_then(|collection| collection.store.as_ref()).is_none_or(|store| store.on == *id)
}

fn rule(disabled: Option<&BTreeSet<DefaultAlert>>, alerts: &[Alert], default: DefaultAlert) -> Option<String> {
    let name = default.to_string();
    (disabled.is_none_or(|disabled| !disabled.contains(&default)) && !alerts.iter().any(|rule| rule.rule.as_ref().split_once('=').is_some_and(|(stated, _)| stated == name))).then_some(name)
}

pub(crate) fn needed(named: &Environment, id: &Id<{ Kind::Machine }>, gateway: Option<&Id<{ Kind::Machine }>>) -> bool {
    enabled(named) && (evaluates_metrics(named, id) || [central(named), observer(named, gateway)].contains(&Some(id)) || named.objectives.iter().any(|objective| objective.on.as_ref() == Some(id)))
}

pub(crate) async fn unit(
    operator: &Operator<'_>,
    named: &Environment,
    id: &Id<{ Kind::Machine }>,
    placement: &Placement,
    gateway: Option<&Id<{ Kind::Machine }>>,
    version: &str,
) -> Result<Option<Unit>, DeploymentError> {
    OptionFuture::from(needed(named, id, gateway).then(async || {
        let probe_from = observer(named, gateway);
        let options = named.monitoring.as_ref();
        let period = named.collection.as_ref().map_or_else(|| zirbana::telemetry::Collection::default().every, |collection| collection.every).into();
        let receivers = named.alert_receivers().map(|receiver| ReceiverSettings::resolve(receiver, &operator.held, NOTIFY_TIMEOUT));
        let routes = placement.routes.iter().filter(|route| probe_from == Some(id) && heartbeat::public(route)).map(|route| route_probe(route, named));
        let path = settings_path(&operator.project, MONITOR);
        let settings = Settings {
            namespace: operator.document.backend.clone(),
            environment: named.id.name().clone(),
            machine: id.name().clone(),
            database: database(&path),
            collection: evaluates_metrics(named, id).then(|| Measurements {
                database: collection::path(&operator.project),
                hosts: machines(named)
                    .filter(|machine| *machine == id || named.collection.as_ref().is_some_and(|collection| collection.store.is_some()))
                    .map(|machine| machine.name().to_string())
                    .collect(),
                scrapes: named
                    .prometheus
                    .iter()
                    .filter(|_| named.collection.as_ref().is_some_and(|collection| collection.store.is_some()) || machines(named).next() == Some(id))
                    .map(zirbana::telemetry::Scrape::identity)
                    .collect(),
            }),
            period,
            retain: options.and_then(|held| held.retain).map_or(DEFAULT_RETENTION, Into::into),
            disabled: options
                .into_iter()
                .flat_map(|held| &held.disabled)
                .copied()
                .chain((collection::requested(named) && !evaluates_metrics(named, id)).then_some(DefaultAlert::CertificateExpiring))
                .collect(),
            rules: named.alerts.clone(),
            receivers: receivers.collect::<Result<_, _>>()?,
            routes: routes.collect::<Result<_, _>>()?,
            objectives: named.objectives.iter().filter(|objective| objective.on.as_ref().or(probe_from) == Some(id)).cloned().collect(),
            health: Health::configure(operator, named, id, gateway, &placement.routes, period),
        };
        let contents = serde_json::to_vec(&settings)?;
        let revision = settings_revision(&contents);
        let service = Service {
            id: ServiceId::new(format!("{}{MONITOR}", service_prefix(&operator.project)), Scope::System),
            program: EngineHome::System.path(Location::Engine { version }).display().to_string(),
            arguments: Duty::command(),
            environment: [(VARIABLE.to_owned(), serde_json::to_string(&Duty::Monitor { path: path.clone(), revision })?)].into(),
            restart: Restart::Always,
            start: Start::Boot,
            ..
        };
        let central = settings.health.as_ref().and_then(|health| health.report.as_ref());
        let controllers =
            OptionFuture::from(central.map(|_| operator.store())).await.transpose()?.map(|store| (store.environment(named.id.name()), operator.host.claimant("configure controller heartbeat")));
        Ok(Unit { path, contents, controllers, service })
    }))
    .await
    .transpose()
}

fn route_probe(route: &Addressed, named: &Environment) -> Result<Route, DeploymentError> {
    let path = route.route.path.as_ref().map_or("/", AsRef::as_ref);
    let endpoint =
        format!("{}{path}", crate::values::public_url(named, route)).parse().map_err(|error: url::ParseError| zirbana_monitoring::InvalidSetting { setting: "route", reason: error.to_string() })?;
    Ok(Route { endpoint, target: route.route.target.clone() })
}

fn database(settings: &Path) -> PathBuf { settings.with_file_name("monitoring.sqlite3") }

pub(crate) async fn run(run: &Run, path: &Path) -> Result<(), DeploymentError> {
    let settings: Settings = zirbana::decoding::read(&fs_err::tokio::read(path).await?)?;
    let store = MonitoringStore::new(&settings.database);
    run.held(async || evaluation::evaluate(run, &settings, &store).await).await
}

pub async fn request(path: &Path, mut input: impl AsyncRead + Unpin, mut output: impl AsyncWrite + Unpin) -> Result<(), DeploymentError> {
    let mut encoded = Vec::new();
    input.read_to_end(&mut encoded).await?;
    let request = zirbana::decoding::read(&encoded)?;
    let store = MonitoringStore::new(path);
    let now = Timestamp::now();
    let settings = async || {
        let file = path.with_file_name(format!("{MONITOR}.json"));
        Ok::<Settings, DeploymentError>(zirbana::decoding::read(&fs_err::tokio::read(file).await?)?)
    };
    let answer = match request {
        Message::List { active, since, limit } => {
            let (alerts, silences) = tokio::join!(store.occurrences(active, since, limit), store.silences(now));
            let (alerts, silences) = (alerts?, silences?);
            let deliveries = store.deliveries(&alerts).await?;
            serde_json::to_value(History { alerts, deliveries, silences })?
        }
        Message::Silence { definition, rule, subject, until, reason } => serde_json::to_value(store.silence(&definition, rule.as_deref(), &subject, until, now, reason.as_deref()).await?)?,
        Message::Acknowledge { occurrence } => serde_json::to_value(store.acknowledge_alert(&occurrence, now).await?)?,
        Message::Observe { definition, evaluation, through } => {
            let settings = settings().await?;
            store.observe(&definition, evaluation, through, &settings.destinations()).await?;
            serde_json::Value::Null
        }
        Message::ObservePage { definition, rule, page, through, pending } => {
            let settings = settings().await?;
            store.observe_page(&definition, &rule, page, through, &settings.destinations()).await?;
            serde_json::to_value(store.accepted(&pending).await?)?
        }
        Message::Membership { expected, next } => serde_json::Value::Bool(next.replace(path, expected).await?),
        Message::ControllerHealth { enrollment, through, healthy } => {
            let settings = settings().await?;
            let report = settings.health.as_ref().map(async |health| health.record(&health.store(), &settings, heartbeat::leader(enrollment), through, healthy).await);
            OptionFuture::from(report).await.transpose()?;
            serde_json::Value::Null
        }
    };
    output.write_all(&serde_json::to_vec(&answer)?).await?;
    output.flush().await?;
    Ok(())
}

async fn connection(operator: &Operator<'_>, named: &Environment, state: &Snapshot, id: &Id<{ Kind::Machine }>) -> Result<Machine, DeploymentError> {
    let declared = named.machines.iter().find(|machine| machine.id == *id).ok_or_else(|| DeploymentError::Unplanned { name: id.name().clone() })?;
    Ok(Machine::from(operator.connections(named).client(declared, state).await?))
}

async fn exchange<Answer: DeserializeOwned>(operator: &Operator<'_>, named: &Environment, state: &Snapshot, id: &Id<{ Kind::Machine }>, message: &Message) -> Result<Answer, DeploymentError> {
    let machine = connection(operator, named, state, id).await?;
    send(&machine, &settings_path(&operator.project, MONITOR), message).await
}

async fn send<Answer: DeserializeOwned>(machine: &Machine, settings: &Path, message: &Message) -> Result<Answer, DeploymentError> {
    let (engine, path) = (engine_path(EngineHome::System), database(settings));
    let (engine, path) = (engine.as_os_str(), path.as_os_str());
    let answer = machine.exec([engine, "internal".as_ref(), "alert-request".as_ref(), path], &serde_json::to_vec(message)?, Privilege::Root).await?;
    Ok(zirbana::decoding::read(&answer)?)
}

pub(crate) async fn on_machines<Answer: DeserializeOwned>(
    run: &Run,
    operator: &Operator<'_>,
    named: &Environment,
    selected: Option<&Name>,
    message: &Message,
) -> Result<Vec<(Name, Result<Answer, DeploymentError>)>, DeploymentError> {
    run.bounded(async || {
        let state = &operator.state().await?;
        let deployed = state.declared.as_deref().unwrap_or(named);
        let gateway = crate::ingress::publications(state)?.into_iter().find(|(_, held)| !held.is_empty()).map(|(_, held)| held.gateway);
        let gateway = gateway.as_ref().or_else(|| deployed.ingress.as_ref().map(|ingress| &ingress.machine));
        let candidates = machines(deployed).filter(|id| selected.map_or_else(|| needed(deployed, id, gateway), |chosen| id.name() == chosen)).collect::<Vec<_>>();
        (!candidates.is_empty())
            .ok_or_else(|| DeploymentError::Destination { name: selected.unwrap_or_else(|| deployed.id.name()).to_string(), reason: "no deployed monitoring machine matches".to_owned() })?;
        let found = stream::iter(candidates).map(async |id| (id.name().clone(), exchange(operator, deployed, state, id, message).await));
        Ok(found.buffered(run.parallel.get()).collect().await)
    })
    .await
}
