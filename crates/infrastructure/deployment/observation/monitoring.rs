use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use jiff::Timestamp;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use url::Url;
use uuid::Uuid;
use zirbana::app::api::Protocol;
use zirbana::app::process::{Grpc, Probe, Ready};
use zirbana::environment::Environment;
use zirbana::errors::Subject;
use zirbana::monitoring::{DefaultAlert, Indicator, Objective};
use zirbana::names::{Name, VariableName};
use zirbana::reference::{Address, Id, Kind};
use zirbana::route::{Target, Visibility};
use zirbana::telemetry::{AlertReceiver, AlertTransport, Scrape};
use zirbana_machine::Machine;
use zirbana_monitoring::alerts::{Alert, AlertIdentity, AlertState, Coverage, Evaluation, Receiver, Rule, Silence};
use zirbana_monitoring::thresholds::{MetricRule, Reading};
use zirbana_monitoring::{InvalidSetting, MonitoringStore};
use zirbana_placement::placement::Placement;
use zirbana_telemetry::{ServiceIdentity, TelemetryStore};

use self::heartbeat::{Leadership, Report};
use self::roles::{Roles, Turn};
use super::duties::HostDuties;
use super::monitors::{StoreQuery, send};
use super::service::Settings;
use super::{Supplied, collection, supplied_headers};
use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::accounts::credentials::Secret;
use crate::accounts::requirements::unset;
use crate::definition::values::public_url;
use crate::host::Run;
use crate::operator::Operator;
use crate::state::controllers::{Session, observe_enrollment};

// --- [MODULES] -------------------------------------------------------------------------

mod evaluation;
mod heartbeat;
mod objectives;
mod remote;
mod reviews;
mod roles;
mod turns;

// --- [VALUES] --------------------------------------------------------------------------

const NOTIFY_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_RETENTION: Duration = Duration::from_hours(90 * 24);
const ROUTES: &str = "routes";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
pub(super) struct Alerting {
    turns: BTreeMap<Turn, Vec<Name>>,
    measurements: Option<Measurements>,
    accept_within: Duration,
    retain: Duration,
    recovery_point: Option<Duration>,
    defaults: BTreeSet<DefaultAlert>,
    rules: Vec<zirbana::telemetry::Alert>,
    receivers: Supplied<Vec<AlertReceiver>>,
    routes: Vec<Route>,
    objectives: Vec<Objective>,
    definitions: BTreeSet<String>,
    report: Option<Report>,
}

impl Alerting {
    pub(super) fn new(duties: &HostDuties<'_>) -> Result<Option<Self>, DeploymentError> {
        const ACCEPTANCE_TIME: Duration = Duration::from_mins(5);
        let HostDuties { operator, placement, machine: id, entrances, .. } = *duties;
        let named = operator.environment;
        if !evaluates(named, id, entrances) {
            return Ok(None);
        }
        let (roles, options, public) = (Roles::new(named, entrances), named.monitoring.as_ref(), operator.probed_routes(placement)?);
        let (turns, is_store, has_routes) = (roles.turns(id), roles.is_store(id), !public.is_empty());
        let is_judged = turns.contains_key(&Turn::Judging) && named.is_observed();
        let receivers = named.alert_receivers().filter(|_| turns.contains_key(&Turn::Judging)).cloned().collect::<Vec<_>>();
        self::receivers(&receivers, &operator.secrets.names, NOTIFY_TIMEOUT).try_for_each(|receiver| receiver.map(drop))?;
        let variables = receivers.iter().flat_map(AlertReceiver::variables).cloned().collect::<Vec<_>>();
        let is_known = |performers: &[&Id<{ Kind::Machine }>]| is_store || performers.contains(&id);
        let judged = is_judged.then_some(["metrics", "machines"]).into_iter().flatten().map(str::to_owned);
        let probed = (has_routes && is_known(&roles.probers)).then(|| ROUTES.to_owned());
        let objectives = named.objectives.iter().filter(|declared| is_known(&roles.performers(declared))).map(|declared| format!("objectives/{}", declared.name));
        let is_delegated = |default: &DefaultAlert| *default == DefaultAlert::CertificateExpiring && named.is_observed() && !is_judged;
        let routes = if turns.contains_key(&Turn::Probing) { public } else { Vec::new() };
        Ok(Some(Self {
            turns,
            measurements: is_judged.then(|| Measurements {
                hosts: named.hosts().map(|machine| &machine.id).filter(|machine| *machine == id || is_store).map(|machine| machine.name().to_string()).collect(),
                scrapes: named.prometheus.iter().filter(|_| is_store || named.hosts().next().is_some_and(|first| first.id == *id)).map(Scrape::identity).collect(),
            }),
            accept_within: options.and_then(|monitoring| monitoring.heartbeat.as_ref()).map_or(ACCEPTANCE_TIME, |heartbeat| heartbeat.every.into()),
            retain: options.and_then(|monitoring| monitoring.keep).map_or(DEFAULT_RETENTION, Into::into),
            recovery_point: named.backup.as_ref().and_then(|policy| policy.continuous.as_ref()).map(|continuous| continuous.recovery_point_objective.into()),
            defaults: named.default_alerts().into_iter().filter(|default| !is_delegated(default)).collect(),
            rules: named.alerts.clone(),
            receivers: Supplied::new(receivers, variables.iter(), &operator.secrets),
            routes,
            objectives: named.objectives.iter().filter(|declared| roles.performers(declared).contains(&id)).cloned().collect(),
            definitions: judged.chain(probed).chain(objectives).collect(),
            report: Report::new(named, &roles, id, has_routes),
        }))
    }

    pub(super) async fn enroll(&self, operator: &Operator<'_>, machine: &Machine, settings: &Path) -> Result<(), DeploymentError> {
        if self.report.is_none() {
            return Ok(());
        }
        let (main, holder) = (operator.partition().await?, operator.host.claimant("configure controller heartbeat"));
        observe_enrollment(&main, &holder, async |session, reader| {
            reader.require_current().await?;
            send::<()>(machine, settings, &Message::Leadership(session)).await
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
        let Supplied { declaration, secrets } = &alerting.receivers;
        let receivers = receivers(declaration, secrets, NOTIFY_TIMEOUT).filter_map(|receiver| receiver.inspect_err(|error| tracing::warn!(%error, "alert receiver unavailable")).ok()).collect();
        Self { settings, alerting, alerts: MonitoringStore::new(&settings.database), observations: TelemetryStore::new(&settings.database), receivers }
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

// --- [RULES]

pub(crate) fn metric(alert: &zirbana::telemetry::Alert, origin: &ServiceIdentity) -> MetricRule {
    let (rule, reading) = (Rule { severity: alert.severity, ..alert.rule.clone() }, if alert.rate { Reading::Rate } else { Reading::Value });
    MetricRule { rule, metric: alert.metric.clone(), origin: ServiceIdentity { name: alert.service.as_ref().map(ToString::to_string), ..origin.clone() }, reading, .. }
}

fn raised<Evidence>(rule: DefaultAlert, subject: impl IntoIterator<Item = (&'static str, String)>, state: AlertState, evidence: Evidence) -> Alert<Evidence> {
    let subject = subject.into_iter().map(|(label, value)| (label.to_owned(), value)).collect();
    Alert { rule: rule.to_string(), subject, state, severity: rule.severity(), since: None, evidence }
}

fn evaluation<Evidence>(
    defaults: &BTreeSet<DefaultAlert>,
    judged: impl IntoIterator<Item = DefaultAlert>,
    alerts: impl IntoIterator<Item = Alert<Evidence>>,
    coverage: Coverage,
) -> Evaluation<Evidence> {
    let rules = judged.into_iter().filter(|rule| defaults.contains(rule)).map(|rule| rule.to_string());
    Evaluation { rules: rules.collect(), alerts: alerts.into_iter().collect(), coverage }
}

// --- [RECEIVERS]

pub(crate) fn receivers<'declared>(
    declared: impl IntoIterator<Item = &'declared AlertReceiver>,
    secrets: &BTreeMap<String, SecretString>,
    timeout: Duration,
) -> impl Iterator<Item = Result<Receiver, DeploymentError>> {
    declared.into_iter().map(move |declared| receiver(declared, secrets, timeout).map_err(|error| error.during(format!("configure alert receiver {}", declared.name))))
}

fn receiver(AlertReceiver { name, transport, minimum, timeout }: &AlertReceiver, secrets: &BTreeMap<String, SecretString>, default: Duration) -> Result<Receiver, DeploymentError> {
    let secret = |variable: &VariableName| secrets.get(variable.as_ref()).ok_or_else(|| unset(&Secret::Named(variable.clone()), Subject::Backend));
    let (name, timeout) = (name.as_ref(), timeout.map_or(default, Into::into));
    let receiver = match transport {
        AlertTransport::Webhook { endpoint, headers } => Receiver::webhook(name, endpoint.as_ref().clone(), supplied_headers(headers.iter().flatten(), secrets)?, timeout),
        AlertTransport::Slack { url } => {
            let endpoint = secret(url)?.expose_secret().parse().map_err(|_| InvalidSetting { setting: "Slack webhook", reason: "requires an HTTP or HTTPS URL".to_owned() })?;
            Receiver::slack(name, endpoint, timeout)
        }
        AlertTransport::PagerDuty { routing_key, endpoint } => Receiver::pagerduty(name, endpoint.as_ref().map(|endpoint| endpoint.as_ref().clone()), secret(routing_key)?.clone(), timeout),
        AlertTransport::Mail { relay, from, to } => Receiver::mail(name, secret(relay)?, from.as_ref(), to.as_ref(), timeout),
    };
    Ok(receiver?.with_minimum(*minimum))
}

// --- [REQUIREMENTS]

pub(crate) fn enabled(named: &Environment) -> bool { named.is_observed() || !named.objectives.is_empty() }

pub(crate) fn evaluates(named: &Environment, id: &Id<{ Kind::Machine }>, entrances: &BTreeSet<Id<{ Kind::Machine }>>) -> bool {
    let roles = Roles::new(named, entrances);
    enabled(named) && (roles.probes(id) || roles.turns(id).contains_key(&Turn::Judging))
}

pub(crate) fn needed(named: &Environment, id: &Id<{ Kind::Machine }>, entrances: &BTreeSet<Id<{ Kind::Machine }>>) -> bool { named.is_observed() || evaluates(named, id, entrances) }

pub(crate) fn requirements(named: &Environment, secrets: &Secrets) -> impl Iterator<Item = DeploymentError> {
    let has_machine = named.hosts().next().is_some() || collection::stores(named).next().is_some();
    let defaults = (enabled(named) && !has_machine).then(|| DeploymentError::Destination { name: named.id.to_string(), reason: "monitoring needs a deployed machine".to_owned() });
    let period = collection::period(named);
    let objectives = named.objectives.iter().filter_map(move |declared| {
        let target = match &declared.of {
            Indicator::Probe { endpoint, .. } => zirbana_monitoring::probes::Target::try_from(endpoint.clone()).map(drop),
            Indicator::Requests { .. } => Ok(()),
        };
        target.and_then(|()| objectives::objective(declared, period)).err().map(|error| DeploymentError::from(error).during(format!("configure objective {}", declared.name)))
    });
    let supplied = named.alert_receivers().filter(|receiver| receiver.variables().all(|name| secrets.names.contains_key(name.as_ref())));
    let receivers = receivers(supplied, &secrets.names, NOTIFY_TIMEOUT).filter_map(Result::err);
    let is_apart = named.monitoring.as_ref().is_some_and(|monitoring| monitoring.heartbeat.is_some()) && collection::stores(named).next().is_none() && named.hosts().nth(1).is_some();
    let heartbeat = is_apart.then(|| crate::errors::unsupported_by(named.id.name(), "a monitoring heartbeat across machines needs a shared observation store"));
    defaults.into_iter().chain(objectives).chain(receivers).chain(heartbeat)
}

impl Operator<'_> {
    pub(crate) fn probed_routes(&self, placement: &Placement) -> Result<Vec<Route>, DeploymentError> {
        let health = |target: &Address| {
            let run = placement.run(target)?;
            let process = self.document.apps.iter().find(|app| app.id == run.process.app)?.process(&run.process.process)?;
            match process.lifecycle(run.port).ready {
                Some(Ready { probe: Probe::Grpc(Grpc { service, .. }), .. }) if process.protocol() == Protocol::Http2 => Some(Question::Health { service }),
                _ => None,
            }
        };
        let public = placement.routes.iter().filter(|route| route.route.visibility == Visibility::Public && route.hostname.wildcard_domain().is_none());
        let routes = public.filter_map(|route| Some((route, route.route.target.declared()?, public_url(self.environment, route).ok()?))).map(|(route, target, url)| {
            let path = route.route.path.as_ref().map_or("/", AsRef::as_ref);
            let endpoint = format!("{url}{path}").parse().map_err(|error: url::ParseError| InvalidSetting { setting: "route", reason: error.to_string() })?;
            Ok(Route { endpoint, target: route.route.target.clone(), question: health(target).filter(|_| path == "/").unwrap_or(Question::Page) })
        });
        routes.collect()
    }
}

// --- [MACHINE]

impl Settings {
    pub(super) async fn evaluate(&self, run: &Run, alerting: &Alerting) -> Result<(), DeploymentError> {
        let monitor = Monitor::new(self, alerting);
        run.serve(async || monitor.watch(run).await).await
    }
}

pub async fn request(path: &Path, mut input: impl AsyncRead + Unpin, mut output: impl AsyncWrite + Unpin) -> Result<(), DeploymentError> {
    let mut encoded = Vec::new();
    input.read_to_end(&mut encoded).await?;
    let settings = async || Settings::read(path).await;
    let answer = match zirbana::decoding::read(&encoded)? {
        Message::Leadership(session) => serde_json::to_value(Leadership::revise(path, move |leadership| leadership.told(session)).await?)?,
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

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use heartbeat::{ControllerHealth, moved};
