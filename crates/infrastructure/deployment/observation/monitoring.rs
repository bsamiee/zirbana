use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use futures::FutureExt;
use itertools::chain;
use jiff::Timestamp;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use url::Url;
use uuid::Uuid;
use zirbana::app::api::Protocol;
use zirbana::daemon::HostDuty;
use zirbana::environment::Environment;
use zirbana::monitoring::{DefaultAlert, Heartbeat, Indicator, Objective};
use zirbana::names::{Name, VariableName};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::{Target, Visibility};
use zirbana::telemetry::{AlertReceiver, AlertTransport, Collection, ObservationStore, Scrape, Telemetry};
use zirbana_docker::Project;
use zirbana_machine::Machine;
use zirbana_monitoring::alerts::{Alert, AlertState, Evaluation, Receiver, Rule, Silence};
use zirbana_monitoring::thresholds::{MetricRule, Reading};
use zirbana_monitoring::{InvalidSetting, MonitoringStore};
use zirbana_placement::placement::Placement;
use zirbana_service_manager::supervision::Check;
use zirbana_telemetry::storage::QueryKind;
use zirbana_telemetry::{ServiceIdentity, TelemetryStore};

use self::heartbeat::Leader;
use self::roles::{Measurements, Role, Work};
use self::turns::Turns;
use super::metrics::Sources;
use super::monitors::send;
use super::{Supplied, external, supplied_headers};
use crate::accounts::Secrets;
use crate::accounts::credentials::Secret;
use crate::host::duty::{Duty, Output};
use crate::host::{Run, ownership};
use crate::operator::Operator;
use crate::state::controllers::{Session, observe_enrollment};
use crate::state::sealed;
use crate::state::work::duties::MonitorSettings;
use crate::{DeploymentError, during};

// --- [MODULES] -------------------------------------------------------------------------

mod evaluation;
mod heartbeat;
mod objectives;
mod reviews;
pub(super) mod roles;
pub(super) mod turns;

// --- [VALUES] --------------------------------------------------------------------------

const DEFAULT_RETENTION: Duration = Duration::from_hours(90 * 24);
const NOTIFY_TIMEOUT: Duration = Duration::from_secs(10);

// --- [TYPES] ---------------------------------------------------------------------------

#[expect(clippy::unsafe_derive_deserialize, reason = "The only unsafe code of its methods is what `tokio::join!` expands to")]
#[derive(Debug, Deserialize, Serialize)]
pub struct Monitor {
    pub(super) backend: Name,
    pub(super) environment: Name,
    pub(super) host: Name,
    pub(super) database: PathBuf,
    pub(super) collection: Collection,
    pub(super) forwarding: Option<Supplied<Telemetry>>,
    pub(super) endpoints: Vec<Scrape>,
    pub(super) sources: Option<Sources>,
    alerting: Option<Alerting>,
}

impl Monitor {
    pub fn new(
        operator: &Operator<'_>,
        placement: &Placement,
        entrances: &BTreeSet<Id<{ Kind::Machine }>>,
        machine: &Id<{ Kind::Machine }>,
        database: PathBuf,
    ) -> Result<Option<Self>, DeploymentError> {
        let named = operator.environment;
        let Some(role) = Role::new(named, entrances, machine) else { return Ok(None) };
        let is_observed = named.is_observed();
        let telemetry = operator.telemetry().filter(|_| is_observed && role.judges());
        Ok(Some(Self {
            backend: operator.document.backend.clone(),
            environment: operator.name().clone(),
            host: machine.name().clone(),
            database,
            collection: named.effective_collection().clone(),
            forwarding: telemetry.map(|telemetry| Supplied::new(telemetry.clone(), telemetry.headers.values(), &operator.secrets)),
            endpoints: operator.scrapes().filter(|_| is_observed && role.scrapes()).collect(),
            sources: is_observed.then(Sources::default),
            alerting: Alerting::new(operator, placement, &role)?,
        }))
    }

    async fn read(path: &Path) -> Result<Self, DeploymentError> { Ok(zirbana::decoding::read(&fs_err::tokio::read(path).await?)?) }

    pub(super) fn project(&self) -> Project { ownership::project(&self.backend, &self.environment) }
    pub(super) fn origin(&self) -> ServiceIdentity { super::origin(&self.project(), &self.environment) }

    pub(super) fn period(&self) -> Duration { self.collection.every.into() }

    pub(super) fn peers(&self) -> impl Iterator<Item = (String, &ObservationStore)> {
        self.collection.stores.iter().filter(|store| *store.on.name() != self.host).map(|store| (self.destination(store.on.name()), store))
    }

    fn is_store(&self, machine: &Name) -> bool { self.collection.stores.iter().any(|store| store.on.name() == machine) }
    fn judges(&self) -> bool { self.collection.stores.is_empty() || self.is_store(&self.host) }
    fn destination(&self, machine: &Name) -> String { format!("{}/{machine}", self.project().name) }

    pub(super) fn recorded(&self, key: &SecretString) -> Result<MonitorSettings, serde_json::Error> {
        let forwarding = self.forwarding.as_ref();
        Ok(MonitorSettings {
            collection: self.sources.as_ref().map(|_| self.collection.clone()),
            telemetry: forwarding.map(|forwarding| forwarding.declaration.clone()),
            credentials: forwarding.map(|forwarding| sealed(key, &forwarding.secrets.iter().map(|(name, secret)| (name, secret.expose_secret())).collect::<BTreeMap<_, _>>())).transpose()?,
            prometheus: self.endpoints.clone(),
            alerting: self.alerting.as_ref().map(|alerting| sealed(key, alerting)).transpose()?,
        })
    }

    pub fn sampling(self, sources: Option<Sources>) -> Result<Self, DeploymentError> {
        self.alerting.iter().flat_map(Alerting::receivers).try_for_each(|receiver| receiver.map(drop))?;
        self.forwarding.iter().try_for_each(|Supplied { declaration, secrets }| external(declaration, secrets).map(drop))?;
        Ok(Self { sources: self.sources.and(sources), ..self })
    }

    pub async fn run(self, run: &Run) -> Result<(), DeploymentError> {
        let (settings, turns, ending) = (&self, &Turns::new(self.host.clone()), run.cancellation.child_token());
        let run = &run.clone().with_cancellation(ending.clone());
        let collecting = self.sources.as_ref().map(|sources| self.collect(run, sources, turns).boxed_local());
        let evaluating = self.alerting.as_ref().map(|alerting| run.serve(async move || Evaluator::new(settings, alerting).watch(run, turns).await).boxed_local());
        let parts = chain!(collecting, evaluating).map(async |part| {
            let _others = ending.clone().drop_guard();
            part.await
        });
        DeploymentError::settled(parts).await
    }

    pub(super) async fn enroll(&self, operator: &Operator<'_>, machine: &Machine) -> Result<(), DeploymentError> {
        if self.alerting.as_ref().and_then(|alerting| alerting.heartbeat.as_ref()).is_none() {
            return Ok(());
        }
        let (main, holder) = (operator.partition().await?, operator.run.claimant("configure controller heartbeat"));
        observe_enrollment(&main, &holder, async |session, reader| {
            reader.require_current().await?;
            send::<()>(machine, &operator.project, &Message::Leadership(session)).await
        })
        .await
    }
}

impl Duty for Monitor {
    const NAME: &'static str = HostDuty::Monitor.into_str();

    async fn perform(self, run: &Run, _: &mut Output<'_>) -> Result<(), DeploymentError> { self.run(run).await }
}

// --- [EVALUATION]

#[derive(Debug, Serialize, Deserialize)]
struct Alerting {
    works: Vec<Work>,
    heartbeat: Option<Heartbeat>,
    retain: Duration,
    recovery_point: Option<Duration>,
    defaults: BTreeSet<DefaultAlert>,
    rules: Vec<zirbana::telemetry::Alert>,
    receivers: Supplied<Vec<AlertReceiver>>,
}

impl Alerting {
    fn new(operator: &Operator<'_>, placement: &Placement, role: &Role<'_>) -> Result<Option<Self>, DeploymentError> {
        let (named, works) = (operator.environment, role.works(operator.probed_routes(placement)?));
        if works.is_empty() {
            return Ok(None);
        }
        let (options, is_judge) = (named.monitoring.as_ref(), role.judges());
        let receivers = || named.alert_receivers().filter(move |_| is_judge);
        Ok(Some(Self {
            works,
            heartbeat: options.filter(|_| is_judge).and_then(|monitoring| monitoring.heartbeat.clone()),
            retain: options.and_then(|monitoring| monitoring.keep).map_or(DEFAULT_RETENTION, Into::into),
            recovery_point: named.backup.as_ref().and_then(|policy| policy.continuous.as_ref()).map(|continuous| continuous.recovery_point_objective.into()),
            defaults: named.default_alerts(),
            rules: named.alerts.clone(),
            receivers: Supplied::new(receivers().cloned().collect(), receivers().flat_map(AlertReceiver::variables), &operator.secrets),
        }))
    }

    fn receivers(&self) -> impl Iterator<Item = Result<Receiver, DeploymentError>> { self.receivers.declaration.iter().map(|declared| receiver(declared, &self.receivers.secrets, NOTIFY_TIMEOUT)) }
}

#[derive(Debug, Serialize, Deserialize)]
struct Route {
    endpoint: Url,
    target: Target,
}

struct Evaluator<'settings> {
    settings: &'settings Monitor,
    alerting: &'settings Alerting,
    alerts: MonitoringStore,
    observations: TelemetryStore,
    receivers: Vec<Receiver>,
}

impl<'settings> Evaluator<'settings> {
    fn new(settings: &'settings Monitor, alerting: &'settings Alerting) -> Self {
        let receivers = alerting.receivers().filter_map(|receiver| receiver.inspect_err(|error| tracing::warn!(%error, "alert receiver unavailable")).ok()).collect();
        Self {
            settings,
            alerting,
            alerts: MonitoringStore::new(&settings.database),
            observations: TelemetryStore::new(&settings.database).with_destinations(settings.peers().map(|(name, _)| name)),
            receivers,
        }
    }

    fn measured(&self) -> Option<(&'settings Work, &'settings Measurements)> { self.alerting.works.iter().find_map(|work| Some((work, work.task.try_as_evaluation_ref()?))) }
    fn objectives(&self) -> impl Iterator<Item = &'settings Objective> + use<'settings> { self.alerting.works.iter().filter_map(|work| work.task.try_as_objective_ref()).map(|declared| &**declared) }

    async fn answer(&self, request: Request, now: Timestamp) -> Result<serde_json::Value, DeploymentError> {
        Ok(match request {
            Request::List { active, since, limit } => serde_json::to_value(self.alerts.history(active, since, limit, now).await?)?,
            Request::Silence(silence) => {
                self.alerts.silence(&silence).await?;
                serde_json::to_value(silence)?
            }
            Request::Acknowledge { occurrence } => serde_json::to_value(self.alerts.acknowledge_alert(occurrence, now).await?)?,
            Request::Observe(evaluation) => {
                self.alerts.observe(&evaluation, &self.receivers).await?;
                serde_json::to_value(self.alerts.accepted(&evaluation).await?)?
            }
            Request::Led { leader, is_healthy } => serde_json::to_value(self.follow_leader(leader, is_healthy).await?)?,
        })
    }
}

// --- [PROTOCOL]

#[derive(Serialize, Deserialize, derive_more::From)]
pub(crate) enum Message {
    Leadership(Option<Session>),
    Query(QueryKind, serde_json::Value),
    #[from]
    Alerts(Request),
}

#[derive(Serialize, Deserialize)]
pub(crate) enum Request {
    List { active: bool, since: Option<Timestamp>, limit: NonZero<u32> },
    Silence(Silence),
    Acknowledge { occurrence: Uuid },
    Observe(Evaluation<serde_json::Value>),
    Led { leader: Leader, is_healthy: bool },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn request(path: &Path, mut input: impl AsyncRead + Unpin, mut output: impl AsyncWrite + Unpin) -> Result<(), DeploymentError> {
    let (mut encoded, now) = (Vec::new(), Timestamp::now());
    input.read_to_end(&mut encoded).await?;
    let answer = match zirbana::decoding::read(&encoded)? {
        Message::Leadership(session) => serde_json::to_value(Leader::revise(path, move |leader| leader.told(session)).await?)?,
        Message::Query(kind, fields) => serde_json::to_value(TelemetryStore::new(&Monitor::read(path).await?.database).read(&kind.query(fields)?, now).await?)?,
        Message::Alerts(request) => {
            let settings = Monitor::read(path).await?;
            let alerting = settings.alerting.as_ref().ok_or_else(|| DeploymentError::refused(&settings.host, "evaluates no alerts"))?;
            Evaluator::new(&settings, alerting).answer(request, now).await?
        }
    };
    output.write_all(&serde_json::to_vec(&answer)?).await?;
    Ok(output.flush().await?)
}

// --- [RULES]

pub(crate) fn metric(alert: &zirbana::telemetry::Alert, origin: &ServiceIdentity) -> MetricRule {
    let (rule, reading) = (Rule { severity: alert.severity, ..alert.rule.clone() }, if alert.rate { Reading::Rate } else { Reading::Value });
    MetricRule { rule, metric: alert.metric.clone(), origin: ServiceIdentity { name: alert.service.as_ref().map(ToString::to_string), ..origin.clone() }, reading, .. }
}

fn raised<Evidence>(rule: DefaultAlert, subject: impl IntoIterator<Item = (&'static str, String)>, state: AlertState, evidence: Evidence) -> Alert<Evidence> {
    let subject = subject.into_iter().map(|(label, value)| (label.to_owned(), value)).collect();
    Alert { rule: rule.to_string(), subject, state, severity: rule.severity(), since: None, evidence }
}

fn enabled_rules(defaults: &BTreeSet<DefaultAlert>, judged: impl IntoIterator<Item = DefaultAlert>) -> BTreeSet<String> {
    judged.into_iter().filter(|rule| defaults.contains(rule)).map(|rule| rule.to_string()).collect()
}

// --- [DELIVERY]

pub(crate) fn receiver(declared: &AlertReceiver, secrets: &BTreeMap<String, SecretString>, default: Duration) -> Result<Receiver, DeploymentError> {
    let AlertReceiver { name, transport, minimum, timeout } = declared;
    let preparing = || {
        let secret = |variable: &VariableName| secrets.get(variable.as_ref()).ok_or_else(|| Secret::Named(variable.clone()).unset(Segment::Backend));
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
        Ok::<_, DeploymentError>(receiver?.with_minimum(*minimum))
    };
    preparing().map_err(during(format_args!("configure alert receiver {}", declared.name)))
}

// --- [REQUIREMENTS]

pub(crate) fn requirements(named: &Environment, secrets: &Secrets) -> impl Iterator<Item = DeploymentError> {
    let collection = named.effective_collection();
    let has_machine = named.hosts().next().is_some() || !collection.stores.is_empty();
    let defaults = (named.is_monitored() && !has_machine).then(|| DeploymentError::refused(&named.id, "monitoring needs a deployed machine"));
    let period = Duration::from(collection.every);
    let objectives = named.objectives.iter().filter_map(move |declared| {
        let target = match &declared.of {
            Indicator::Probe { endpoint, .. } => zirbana_monitoring::probes::Target::try_from(endpoint.clone()).map(drop),
            Indicator::Requests { .. } => Ok(()),
        };
        target.and_then(|()| objectives::objective(declared, period)).err().map(|error| DeploymentError::from(error).during(format!("configure objective {}", declared.name)))
    });
    let supplied = named.alert_receivers().filter(|receiver| receiver.variables().all(|name| secrets.names.contains_key(name.as_ref())));
    let receivers = supplied.filter_map(|declared| receiver(declared, &secrets.names, NOTIFY_TIMEOUT).err());
    let is_apart = named.monitoring.as_ref().is_some_and(|monitoring| monitoring.heartbeat.is_some()) && collection.stores.is_empty() && named.hosts().nth(1).is_some();
    let heartbeat = is_apart.then(|| DeploymentError::refused(named.id.name(), "a monitoring heartbeat across machines needs a shared observation store"));
    defaults.into_iter().chain(objectives).chain(receivers).chain(heartbeat)
}

impl Operator<'_> {
    fn probed_routes(&self, placement: &Placement) -> Result<Vec<Route>, DeploymentError> {
        let health = |target: &Address| {
            let Some((run, ready)) = placement.run(target).and_then(|run| Some((run, run.keep.ready.as_ref()?))) else { return Ok(None) };
            let process = self.document.process(&run.process);
            let is_called = process.is_some_and(|process| process.protocol() == Protocol::Http2);
            Ok::<_, DeploymentError>(match ready.check(run.port).map_err(|unknown| DeploymentError::refused(target, unknown))? {
                Check::Grpc { service, .. } if is_called => Some(service.unwrap_or_default()),
                Check::Grpc { .. } | Check::Http { .. } | Check::Tcp(_) | Check::Command(_) => None,
            })
        };
        let public = placement.routes.iter().filter(|route| route.route.visibility() == Visibility::Public && route.hostname.wildcard_domain().is_none());
        let routes = public.filter_map(|route| Some((route, route.route.target.declared()?, self.url(route).ok()?))).map(|(route, target, url)| {
            let path = route.route.path.as_ref().map_or("/", AsRef::as_ref);
            let service = health(target)?.filter(|_| path == "/").map(|service| format!("{}/{service}", url.replacen("http", "grpc", 1)));
            let endpoint = service.unwrap_or_else(|| format!("{url}{path}")).parse().map_err(|error: url::ParseError| InvalidSetting { setting: "route", reason: error.to_string() })?;
            Ok(Route { endpoint, target: route.route.target.clone() })
        });
        routes.collect()
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use heartbeat::moved;
