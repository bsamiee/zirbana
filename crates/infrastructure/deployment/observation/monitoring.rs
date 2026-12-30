use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::path::Path;

use jiff::Timestamp;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use url::Url;
use uuid::Uuid;
use zirbana::app::api::Protocol;
use zirbana::app::process::{Grpc, Probe, Ready};
use zirbana::daemon::HostDuty;
use zirbana::environment::Environment;
use zirbana::monitoring::{DefaultAlert, Indicator, Objective};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind};
use zirbana::route::{Target, Visibility};
use zirbana::telemetry::Alert;
use zirbana_machine::Machine;
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::alerts::{AlertIdentity, Evaluation, Receiver, Rule, Silence};
use zirbana_monitoring::thresholds::{MetricRule, Reading};
use zirbana_placement::placement::Placement;
use zirbana_telemetry::{ServiceIdentity, TelemetryStore};

use self::heartbeat::{Leadership, Report};
use self::notifications::ReceiverSettings;
use self::roles::{Roles, installed, installed_stores, judges};
use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::host::Run;
use crate::host::paths::{EngineHome, Location};
use crate::machines::daemons::settings_path;
use crate::observation::collection;
use crate::observation::duties::HostDuties;
use crate::observation::service::Settings;
use crate::observation::stores::{StoreQuery, first_answer};
use crate::operator::Operator;
use crate::plan::inventory::each;
use crate::state::Snapshot;
use crate::state::controllers::{Session, observe_enrollment};
use crate::state::work::duties::MonitorSettings;

// --- [MODULES] -------------------------------------------------------------------------

mod continuity;
mod evaluation;
mod heartbeat;
pub(crate) mod notifications;
mod objectives;
mod remote;
mod roles;
mod turns;

pub(crate) use continuity::{backups, controller, dead_letters, drift, rehearsals};
pub(crate) use heartbeat::{ControllerHealth, heartbeat_prerequisite, moved, tell_leadership};
pub(crate) use roles::machines;

// --- [VALUES] --------------------------------------------------------------------------

const NOTIFY_TIMEOUT: Duration = Duration::from_secs(10);
const ACCEPTANCE_TIME: Duration = Duration::from_mins(5);
const DEFAULT_RETENTION: Duration = Duration::from_hours(90 * 24);
const ROUTES: &str = "routes";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
pub(super) struct Alerting {
    judging: Option<Vec<Name>>,
    probing: Option<Vec<Name>>,
    measurements: Option<Measurements>,
    accept_within: Duration,
    retain: Duration,
    recovery_point: Option<Duration>,
    disabled: BTreeSet<DefaultAlert>,
    rules: Vec<Alert>,
    receivers: Vec<ReceiverSettings>,
    routes: Vec<Route>,
    objectives: Vec<Objective>,
    definitions: BTreeSet<String>,
    report: Option<Report>,
}

impl Alerting {
    pub(super) fn new(duties: &HostDuties<'_>) -> Result<Option<Self>, DeploymentError> {
        let HostDuties { operator, environment: named, placement, machine: id, entrances, .. } = *duties;
        if !evaluates(named, id, entrances) {
            return Ok(None);
        }
        let (roles, options, public) = (Roles::new(named, entrances), named.monitoring.as_ref(), routes(operator.document, named, placement)?);
        let (judging, probing) = (roles.judging(id), roles.probing(id));
        let is_store = roles.is_store(id);
        let is_judged = judging.is_some() && named.is_observed();
        let receivers = receivers(named, &operator.held, NOTIFY_TIMEOUT).filter(|_| judging.is_some()).collect::<Result<_, _>>()?;
        let is_known = |performers: &[&Id<{ Kind::Machine }>]| is_store || performers.contains(&id);
        let judged = is_judged.then_some(["metrics", "machines"]).into_iter().flatten().map(str::to_owned);
        let has_routes = !public.is_empty();
        let probed = (has_routes && is_known(&roles.probers)).then(|| ROUTES.to_owned());
        let objectives = named.objectives.iter().filter(|declared| is_known(&roles.performers(declared))).map(|declared| format!("objectives/{}", declared.name));
        let routes = if probing.is_some() { public } else { Vec::new() };
        Ok(Some(Self {
            judging,
            probing,
            measurements: is_judged.then(|| Measurements {
                hosts: machines(named).filter(|machine| *machine == id || is_store).map(|machine| machine.name().to_string()).collect(),
                scrapes: named.prometheus.iter().filter(|_| is_store || machines(named).next() == Some(id)).map(zirbana::telemetry::Scrape::identity).collect(),
            }),
            accept_within: options.and_then(|monitoring| monitoring.heartbeat.as_ref()).map_or(ACCEPTANCE_TIME, |heartbeat| heartbeat.every.into()),
            retain: options.and_then(|monitoring| monitoring.keep).map_or(DEFAULT_RETENTION, Into::into),
            recovery_point: named.backup.as_ref().and_then(|policy| policy.continuous.as_ref()).map(|continuous| continuous.recovery_point_objective.into()),
            disabled: options.into_iter().flat_map(|monitoring| &monitoring.disabled).copied().chain((named.is_observed() && !is_judged).then_some(DefaultAlert::CertificateExpiring)).collect(),
            rules: named.alerts.clone(),
            receivers,
            routes,
            objectives: named.objectives.iter().filter(|declared| roles.performers(declared).contains(&id)).cloned().collect(),
            definitions: judged.chain(probed).chain(objectives).collect(),
            report: Report::new(named, &roles, id, has_routes),
        }))
    }

    pub(super) async fn enroll(&self, duties: &HostDuties<'_>, machine: &Machine) -> Result<(), DeploymentError> {
        let HostDuties { operator, environment, .. } = *duties;
        if self.report.is_none() {
            return Ok(());
        }
        let main = operator.store().await?.environment(environment.id.name());
        let settings = settings_path(&operator.project, HostDuty::Monitor.into_str());
        let holder = operator.host.claimant("configure controller heartbeat");
        observe_enrollment(&main, &holder, async |session, reader| {
            reader.require_current().await?;
            send::<()>(machine, &settings, &Message::Leadership(session)).await
        })
        .await
    }
}

#[derive(Serialize, Deserialize)]
struct Measurements {
    hosts: BTreeSet<String>,
    scrapes: BTreeSet<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Route {
    endpoint: Url,
    target: Target,
    question: Question,
}

#[derive(Serialize, Deserialize)]
enum Question {
    Page,
    Health { service: Option<String> },
}

struct Monitor<'settings> {
    settings: &'settings Settings,
    alerting: &'settings Alerting,
    alerts: MonitoringStore,
    observations: TelemetryStore,
    receivers: Vec<Receiver>,
}

impl<'settings> Monitor<'settings> {
    fn new(settings: &'settings Settings, alerting: &'settings Alerting) -> Self {
        let receivers = alerting.receivers.iter().filter_map(|declared| declared.receiver().inspect_err(|error| tracing::warn!(%error, "alert receiver unavailable")).ok());
        Self { settings, alerting, alerts: MonitoringStore::new(&settings.database), observations: TelemetryStore::new(&settings.database), receivers: receivers.collect() }
    }

    async fn answer(&self, request: Request, now: Timestamp) -> Result<serde_json::Value, DeploymentError> {
        Ok(match request {
            Request::List { active, since, limit } => serde_json::to_value(self.alerts.history(active, since, limit, now).await?)?,
            Request::Silence(silence) => {
                self.alerts.silence(&silence).await?;
                serde_json::to_value(silence)?
            }
            Request::Acknowledge { occurrence } => serde_json::to_value(self.alerts.acknowledge_alert(occurrence, now).await?)?,
            Request::Observe { definition, evaluation, through, awaited } => {
                self.alerts.observe(&definition, &evaluation, through, &self.receivers).await?;
                serde_json::to_value(self.alerts.accepted(&awaited).await?)?
            }
            Request::ControllerHealth { health, reached, off } => serde_json::to_value(health.record(self, reached, off).await?)?,
        })
    }
}

#[derive(Serialize, Deserialize, derive_more::From)]
pub(crate) enum Message {
    Leadership(Option<Session>),
    Query(Box<StoreQuery>),
    #[from]
    Alerts(Request),
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Request {
    List { active: bool, since: Option<Timestamp>, limit: NonZero<u32> },
    Silence(Silence),
    Acknowledge { occurrence: Uuid },
    Observe { definition: String, evaluation: Evaluation<serde_json::Value>, through: Timestamp, awaited: Vec<AlertIdentity> },
    ControllerHealth { health: ControllerHealth, reached: BTreeSet<Name>, off: BTreeSet<Name> },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn metric(alert: &Alert, origin: &ServiceIdentity) -> (MetricRule, ServiceIdentity) {
    let (rule, reading) = (Rule { severity: alert.severity, ..alert.rule.clone() }, if alert.rate { Reading::Rate } else { Reading::Value });
    (MetricRule { rule, metric: alert.metric.clone(), reading, .. }, ServiceIdentity { name: alert.service.as_ref().map(ToString::to_string), ..origin.clone() })
}

pub(crate) fn receivers(named: &Environment, secrets: &Secrets, timeout: Duration) -> impl Iterator<Item = Result<ReceiverSettings, DeploymentError>> {
    named.alert_receivers().map(move |receiver| ReceiverSettings::resolve(receiver, secrets, timeout))
}

pub(crate) fn enabled(named: &Environment) -> bool { named.is_observed() || !named.objectives.is_empty() }

pub(crate) fn requirements(named: &Environment, secrets: &Secrets) -> impl Iterator<Item = DeploymentError> {
    let defaults = (enabled(named) && judges(named).is_empty()).then(|| DeploymentError::Destination { name: named.id.to_string(), reason: "monitoring needs a deployed machine".to_owned() });
    let period = collection::period(named);
    let objectives = named.objectives.iter().filter_map(move |declared| {
        let target = match &declared.of {
            Indicator::Probe { endpoint, .. } => zirbana_monitoring::probes::Target::try_from(endpoint.clone()).map(drop),
            Indicator::Requests { .. } => Ok(()),
        };
        target.and_then(|()| objectives::objective(declared, period)).err().map(|error| DeploymentError::from(error).during(format!("configure objective {}", declared.name)))
    });
    let receivers = named
        .alert_receivers()
        .filter(move |receiver| receiver.variables().all(|name| secrets.names.contains_key(name.as_ref())))
        .filter_map(move |receiver| ReceiverSettings::resolve(receiver, secrets, NOTIFY_TIMEOUT).and_then(|settings| settings.receiver().map(drop)).err());
    defaults.into_iter().chain(objectives).chain(receivers)
}

fn rule(disabled: Option<&BTreeSet<DefaultAlert>>, alerts: &[Alert], default: DefaultAlert) -> Option<String> {
    let name = default.to_string();
    (disabled.is_none_or(|disabled| !disabled.contains(&default)) && !alerts.iter().any(|alert| alert.rule.name == name)).then_some(name)
}

pub(crate) fn needed(named: &Environment, id: &Id<{ Kind::Machine }>, entrances: &BTreeSet<Id<{ Kind::Machine }>>) -> bool { named.is_observed() || evaluates(named, id, entrances) }

pub(crate) fn evaluates(named: &Environment, id: &Id<{ Kind::Machine }>, entrances: &BTreeSet<Id<{ Kind::Machine }>>) -> bool {
    let roles = Roles::new(named, entrances);
    enabled(named) && (roles.judging(id).is_some() || roles.probes(id))
}

pub(crate) fn routes(document: &Document, named: &Environment, placement: &Placement) -> Result<Vec<Route>, DeploymentError> {
    let health = |target: &Address| {
        let run = placement.processes.iter().find(|run| Address::from(&run.process) == *target)?;
        let process = document.apps.iter().find(|app| app.id == run.process.app)?.process(&run.process.process)?;
        match process.lifecycle(run.port).ready {
            Some(Ready { probe: Probe::Grpc(Grpc { service, .. }), .. }) if process.protocol() == Protocol::Http2 => Some(Question::Health { service }),
            _ => None,
        }
    };
    let public = placement.routes.iter().filter(|route| route.route.visibility == Visibility::Public && route.hostname.wildcard_domain().is_none());
    let routes = public.filter_map(|route| Some((route, route.route.target.declared()?, crate::definition::values::public_url(named, route).ok()?))).map(|(route, target, url)| {
        let path = route.route.path.as_ref().map_or("/", AsRef::as_ref);
        let endpoint = format!("{url}{path}").parse().map_err(|error: url::ParseError| zirbana_monitoring::InvalidSetting { setting: "route", reason: error.to_string() })?;
        Ok(Route { endpoint, target: route.route.target.clone(), question: health(target).filter(|_| path == "/").unwrap_or(Question::Page) })
    });
    routes.collect()
}

pub(super) async fn evaluate(run: &Run, settings: &Settings, alerting: &Alerting) -> Result<(), DeploymentError> {
    let monitor = Monitor::new(settings, alerting);
    run.serve(async || monitor.watch(run).await).await
}

pub async fn request(path: &Path, mut input: impl AsyncRead + Unpin, mut output: impl AsyncWrite + Unpin) -> Result<(), DeploymentError> {
    let mut encoded = Vec::new();
    input.read_to_end(&mut encoded).await?;
    let settings = async || Settings::read(path).await;
    let answer = match zirbana::decoding::read(&encoded)? {
        Message::Leadership(session) => serde_json::to_value(Leadership::revise(path, move |held| held.told(session)).await?)?,
        Message::Query(query) => query.answer(&TelemetryStore::new(&settings().await?.database)).await?,
        Message::Alerts(request) => {
            let settings = settings().await?;
            let alerting = settings.alerting.as_ref().ok_or_else(|| DeploymentError::Destination { name: settings.host.to_string(), reason: "evaluates no alerts".to_owned() })?;
            Monitor::new(&settings, alerting).answer(request, Timestamp::now()).await?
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

pub(super) async fn exchange<Answer: DeserializeOwned>(
    operator: &Operator<'_>,
    named: &Environment,
    state: &Snapshot,
    id: &Id<{ Kind::Machine }>,
    message: &Message,
) -> Result<Answer, DeploymentError> {
    let machine = connection(operator, named, state, id).await?;
    send(&machine, &settings_path(&operator.project, HostDuty::Monitor.into_str()), message).await
}

async fn send<Answer: DeserializeOwned>(machine: &Machine, settings: &Path, message: &Message) -> Result<Answer, DeploymentError> {
    let engine = EngineHome::System.path(Location::CurrentEngine);
    let answer = machine.root().open([engine.as_os_str(), "internal".as_ref(), "alert-request".as_ref(), settings.as_os_str()]).await?.success(serde_json::to_vec(message)?.as_slice()).await?;
    Ok(zirbana::decoding::read(&answer)?)
}

pub(crate) async fn on_monitors<Answer: DeserializeOwned>(
    run: &Run,
    operator: &Operator<'_>,
    named: &Environment,
    selected: Option<&Name>,
    message: &Message,
) -> Result<Vec<(Name, Result<Answer, DeploymentError>)>, DeploymentError> {
    run.bounded(async || {
        let state = &operator.state().await?;
        let deployed = state.declared.as_deref().unwrap_or(named);
        let ask = async |id: &Id<{ Kind::Machine }>| exchange(operator, deployed, state, id, message).await;
        let stores = installed_stores(deployed, state);
        if selected.is_none() && !stores.is_empty() {
            let asked = first_answer(stores, ask).await;
            let asked = asked.map_or_else(|failures| failures.into_iter().map(|(id, error)| (id, Err(error))).collect(), |(id, answer)| vec![(id, Ok(answer))]);
            return Ok(asked.into_iter().map(|(id, answer)| (id.name().clone(), answer)).collect());
        }
        let is_asked = |(id, settings): &(&Id<{ Kind::Machine }>, &MonitorSettings)| selected.map_or_else(|| settings.alerting.is_some(), |chosen| id.name() == chosen);
        let candidates = installed(deployed, state).filter(is_asked).map(|(id, _)| id).collect::<Vec<_>>();
        (!candidates.is_empty())
            .ok_or_else(|| DeploymentError::Destination { name: selected.unwrap_or_else(|| deployed.id.name()).to_string(), reason: "no deployed monitoring machine matches".to_owned() })?;
        Ok(each(candidates, run.parallel, async |id| (id.name().clone(), ask(id).await)).await)
    })
    .await
}
