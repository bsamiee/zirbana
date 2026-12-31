use core::fmt;
use core::future::pending;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use backon::{ExponentialBuilder, Retryable};
use futures::StreamExt;
use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use sd_notify::{NotifyState, notify};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::{Interval, MissedTickBehavior, interval};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, RecordedAddress};
use zirbana_machine::Machine;
use zirbana_provisioning::record::Record;
use zirbana_state::records::Fingerprint;
use zirbana_state::{Partition, Replaceable, StateFailure};

use self::duties::Schedule;
use self::installation::{Configuration, Installation};
use self::update::Standing;
use crate::errors::unsupported_by;
use crate::grants::imports::Absence;
use crate::host::{Host, Run};
use crate::observation::Observer;
use crate::operator::{Context, Operator};
use crate::state::Snapshot;
use crate::state::controllers::{Fleet, Heartbeat, Member, Received, Role, Trial, Update};
use crate::state::release::{RefusedStart, WaitingVersion};
use crate::state::work::workloads::Attempt;
use crate::{Cancel, DeploymentError};

// --- [MODULES] -------------------------------------------------------------------------

pub mod duties;
mod enrollment;
mod heartbeat;
mod installation;
mod leadership;
pub(crate) mod machines;
pub(crate) mod scaling;
pub mod update;
pub mod worker;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STATUS]

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub environment: Name,
    pub leader: Option<Name>,
    pub machines: BTreeMap<Name, ControllerStatus>,
    #[schemars(with = "BTreeMap<Name, String>")]
    pub silent: BTreeMap<Name, Timestamp>,
    pub unmet: BTreeMap<Address, UnmetDemand>,
    pub waiting: BTreeMap<Address, WaitingApp>,
    pub unread: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WaitingApp {
    #[schemars(with = "String")]
    pub since: Timestamp,
    pub missing: BTreeMap<RecordedAddress, Absence>,
    pub refused: Option<RefusedStart>,
    pub failed_tasks: BTreeSet<Address>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[expect(clippy::module_name_repetitions, reason = "`Status` is that of all controllers of an environment")]
pub struct ControllerStatus {
    #[serde(flatten)]
    pub report: ControllerReport,
    pub requested: Option<Request>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "state", rename_all = "camelCase", rename_all_fields = "camelCase")]
#[expect(clippy::module_name_repetitions, reason = "`Report` alone names no source where readers import it")]
pub enum ControllerReport {
    Moved,
    Enrolled,
    Unread,
    Reported {
        active: bool,
        version: String,
        #[schemars(with = "String")]
        last_seen: Timestamp,
        refused: Option<RefusedEngine>,
        #[schemars(with = "BTreeMap<String, Failure>")]
        failures: BTreeMap<Duty, Failure>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "state", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Request {
    Fulfilled,
    Open { version: String },
    Withheld { reason: String },
}

impl Request {
    fn new(update: &Update, member: &Member, running: Option<Standing>) -> Option<Self> {
        match (update.version(member), &member.obstacle) {
            (_, Some(reason)) => Some(Self::Withheld { reason: reason.clone() }),
            (Some(_), None) if running == Some(Standing::Updated) => Some(Self::Fulfilled),
            (Some(version), None) => Some(Self::Open { version: version.to_owned() }),
            (None, None) => None,
        }
    }
}

impl fmt::Display for Request {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fulfilled => Ok(()),
            Self::Open { version } => write!(out, ", asked to follow with engine {version}"),
            Self::Withheld { reason } => write!(out, ", stays as it is: {reason}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RefusedEngine {
    pub version: String,
    #[schemars(with = "String")]
    pub since: Timestamp,
    pub reason: String,
}

impl RefusedEngine {
    fn of(Trial { version, since, refusal, .. }: &Trial) -> Option<Self> { Some(Self { version: version.clone(), since: *since, reason: refusal.clone()? }) }
}

impl fmt::Display for Status {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let environment = &self.environment;
        writeln!(out, "Controllers of {environment}")?;
        self.machines.iter().try_for_each(|(machine, ControllerStatus { report, requested })| {
            match report {
                ControllerReport::Moved => write!(out, "  {machine} needs reinstallation at the new store")?,
                ControllerReport::Enrolled => write!(out, "  {machine} enrolled, awaiting first report")?,
                ControllerReport::Unread => write!(out, "  {machine} reports in the format of another engine version")?,
                ControllerReport::Reported { active, version, last_seen, .. } => {
                    let role = match (self.leader.as_ref() == Some(machine), active) {
                        (true, _) => "leader",
                        (false, true) => "standby",
                        (false, false) => "offline",
                    };
                    write!(out, "  {machine} {role}, engine {version}, last seen {last_seen}")?;
                }
            }
            match (requested, report) {
                (Some(Request::Open { version: next }), ControllerReport::Reported { version, .. }) if next == version => writeln!(out, ", asked to follow with another definition")?,
                (requested, _) => writeln!(out, "{}", requested.iter().format(""))?,
            }
            let ControllerReport::Reported { refused, failures, .. } = report else { return Ok(()) };
            refused.iter().try_for_each(|RefusedEngine { version, since, reason }| writeln!(out, "    refused engine {version} at {since}: {reason}"))?;
            failures.iter().try_for_each(|(duty, Failure { since, reason })| writeln!(out, "    {duty} fails since {since}: {reason}"))
        })?;
        self.silent.iter().try_for_each(|(machine, since)| {
            writeln!(out, "  {machine} is in service, and its controller is silent since {since}. `zirbana controller install {environment} machine:{machine}` starts it again")
        })?;
        self.unmet.iter().try_for_each(|(process, unmet)| writeln!(out, "  {process} is short {unmet}"))?;
        self.waiting.iter().try_for_each(|(app, WaitingApp { since, missing, refused, failed_tasks })| {
            match refused {
                Some(RefusedStart { at, .. }) if failed_tasks.is_empty() =>
                    writeln!(out, "  {app} waited for an import since {since}, and its start was refused at {at}. The next `zirbana apply {environment}` tries it again"),
                Some(RefusedStart { at, .. }) => writeln!(out, "  {app} waited for an import since {since}, and its start was refused at {at}"),
                None if missing.is_empty() => writeln!(out, "  {app} waited for an import since {since} and has it now. The next repair starts it"),
                None => writeln!(out, "  {app} waits for an import since {since}"),
            }?;
            missing.iter().try_for_each(|(contract, absence)| writeln!(out, "    {}", absence.of(contract)))?;
            refused.iter().flat_map(|refused| &refused.reasons).try_for_each(|(address, reason)| writeln!(out, "    {address}: {reason}"))?;
            failed_tasks.iter().try_for_each(|task| writeln!(out, "    `zirbana repeat {task} {environment} --apply` runs {task} again and releases the app"))
        })?;
        self.unread.iter().try_for_each(|reason| writeln!(out, "  could not read which apps wait for an import: {reason}"))
    }
}

// --- [CONTROLLER]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Stop,
    Restart,
}

struct Controller {
    configuration: Configuration,
    bundle: Fingerprint,
    document: Document,
    host: Host,
    fleet: Fleet,
    store: Arc<Replaceable>,
    leading: watch::Sender<Option<Schedule>>,
    trial: watch::Sender<Option<Trial>>,
    unmet: watch::Sender<BTreeMap<Address, UnmetDemand>>,
    observer: Observer,
    installation: Installation,
    revision: PathBuf,
    credentials: Option<SystemTime>,
}

impl Controller {
    async fn open(run: &Run, host: &Host, path: &Path) -> Result<Self, DeploymentError> {
        let revision = fs_err::tokio::canonicalize(path).await?;
        let configuration = zirbana::decoding::read::<Configuration>(&fs_err::tokio::read(&revision).await?)?;
        let document = Document::decode(&serde_json::to_vec(&configuration.bundle.document)?)?;
        let installation = Installation::new(&Context::new(run, host, &document).operator(&configuration.environment)?);
        let root = configuration.settings.workspace.clone().unwrap_or_else(|| installation.root.clone());
        let host = Host { root, workspace: None, ..host.clone() };
        let credentials = modified(configuration.settings.credentials.as_deref()).await?;
        let Fleet { main, enrollment, location } = Context::new(run, &host, &document).operator(&configuration.environment)?.controller_fleet().await?;
        let store = Arc::new(Replaceable::new(Arc::clone(&main.store)));
        let over = |partition: Partition| Partition { store: store.clone(), ..partition };
        let fleet = Fleet { main: over(main), enrollment: over(enrollment), location };
        let bundle = Fingerprint::of(&configuration.bundle)?;
        let trial = installation.trial().await?.filter(|trial| trial.bundle != bundle).map(Trial::resumed);
        let (leading, trial) = (watch::Sender::new(None), watch::Sender::new(trial));
        Ok(Self { configuration, bundle, document, host, fleet, store, leading, trial, unmet: watch::Sender::default(), observer: Observer::default(), installation, revision, credentials })
    }

    fn operator<'run>(&'run self, run: &'run Run) -> Result<Operator<'run>, DeploymentError> { Context::new(run, &self.host, &self.document).operator(&self.configuration.environment) }

    async fn begin(&self, run: &Run, record: fn(&Fleet, Uuid) -> zirbana_state::Document<Heartbeat>) -> Result<(), DeploymentError> {
        let operator = self.operator(run)?;
        run.bounded(async || operator.require_readable_runs(&self.fleet.main, &self.fleet.state().await?).await).await?;
        self.heartbeat(run, record).await.map(drop)
    }

    async fn begin_on_trial(&self, run: &Run) -> Result<(), DeploymentError> {
        let begun = self.begin(run, Fleet::trial_heartbeat).await;
        let removed = self.fleet.trial_heartbeat(self.configuration.member).remove().await;
        DeploymentError::cleaned(begun, removed.map_err(DeploymentError::from))
    }

    fn period(&self) -> Duration { self.fleet.main.lease / 6 }

    fn report<T>(&self, operation: impl fmt::Display, result: Result<T, DeploymentError>) -> Option<T> {
        match result {
            Err(DeploymentError::Ended { cancel: Cancel::Requested | Cancel::Signal(_), .. }) => None,
            result => result.inspect_err(|error| tracing::warn!(environment = %self.configuration.environment, %operation, error = %Report::new(error), "controller operation failed")).ok(),
        }
    }

    async fn is_superseded(&self) -> io::Result<bool> {
        let revision = fs_err::tokio::canonicalize(self.installation.document()).await?;
        Ok(revision != self.revision || modified(self.configuration.settings.credentials.as_deref()).await? != self.credentials)
    }

    async fn serve(&self, run: &Run) -> Result<Exit, DeploymentError> {
        let operator = self.operator(run)?;
        let (enrollments, cancellation) = (watch::Sender::new(None), CancellationToken::new());
        let leading = self.stand_by(run.clone().with_cancellation(cancellation.clone()), changes(&enrollments));
        let updating = changes(&enrollments).filter_map(async |enrollment| self.report("update the engine", self.update(run, &enrollment).await).flatten());
        let location = || Some(self.member(enrollments.borrow().as_ref()?)?.0.clone());
        let observing = run.with_connections(async |run| self.observer.observe(&operator.with_run(run), &location, self.period(), self.fleet.main.lease / 3).await);
        let pruning = async {
            let pruned = Machine::LOCAL.root().while_locked(&self.installation.lock, self.installation.prune(), DeploymentError::from).await;
            self.report("remove superseded controller engines", pruned);
            pending().await
        };
        let staying = async {
            let mut updating = pin!(updating);
            let ended = tokio::select! {
                biased;
                _ = run.interrupted() => Ok(Exit::Stop),
                ended = self.announce(run, &enrollments) => ended,
                Some(exit) = updating.next() => Ok(exit),
                never = observing => never,
                never = pruning => never,
            };
            cancellation.cancel();
            self.report("forget an unfinished engine update", self.forget_trial().await);
            ended
        };
        tokio::join!(staying, leading).0
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SERVICE]

pub async fn serve(run: &Run, host: &Host, path: &Path) -> Result<Exit, DeploymentError> {
    let run = run.unlimited();
    let serving = async {
        let controller = Controller::open(&run, host, path).await?;
        controller.report("read what the duties need", controller.begin(&run, Fleet::heartbeat).await);
        controller.serve(&run).await
    };
    match Box::pin(serving).await {
        Err(DeploymentError::Store(error @ StateFailure::Moved { .. })) => {
            tracing::warn!(%error, "controller state moved, install the controller for its new store");
            tell_systemd("its state moved to another store");
            Ok(Exit::Stop)
        }
        ended => ended,
    }
}

pub async fn prove(run: &Run, host: &Host, path: &Path) -> Result<(), DeploymentError> {
    const PATIENCE: Duration = Duration::from_secs(20);
    let run = run.unlimited();
    let beginning = || Box::pin(async { Controller::open(&run, host, path).await?.begin_on_trial(&run).await });
    beginning.retry(ExponentialBuilder::default().with_total_delay(Some(PATIENCE)).without_max_times()).when(|error| error.class().is_transient()).await
}

fn tell_systemd(status: &str) { notify(&[NotifyState::Ready, NotifyState::Status(status)]).unwrap_or_else(|error| tracing::warn!(%error, "systemd did not take the status of this controller")); }

fn every(period: Duration) -> Interval {
    let mut clock = interval(period);
    clock.set_missed_tick_behavior(MissedTickBehavior::Skip);
    clock
}

fn changes<T: Clone>(latest: &watch::Sender<Option<T>>) -> impl futures::Stream<Item = T> + use<T> {
    let values = futures::stream::unfold(latest.subscribe(), async |mut latest| {
        latest.changed().await.ok()?;
        let value = latest.borrow_and_update().clone();
        Some((value, latest))
    });
    values.filter_map(core::future::ready)
}

async fn modified(credentials: Option<&Path>) -> io::Result<Option<SystemTime>> { OptionFuture::from(credentials.map(async |file| fs_err::tokio::metadata(file).await?.modified())).await.transpose() }

// --- [FLEET]

impl Operator<'_> {
    async fn controller_fleet(&self) -> Result<Fleet, DeploymentError> {
        self.document.state.is_some().ok_or_else(|| unsupported_by(self.name(), "controllers need a shared state store"))?;
        self.run.bounded(async || Ok(Fleet::open(self.partition().await?).await?)).await
    }

    pub async fn controllers(&self) -> Result<Status, DeploymentError> {
        let fleet = self.controller_fleet().await?;
        let reading = async || {
            let enrollment = fleet.read().await?;
            let roster = fleet.roster(&enrollment).await?;
            let bundle = enrollment.desired.as_ref().map(|update| Fingerprint::of(&update.bundle)).transpose()?;
            let (leader, unmet) = roster.leader().map(|(machine, unmet)| (machine.name().clone(), unmet.clone())).unzip();
            let (waiting, silent, unread) = match fleet.state().await {
                Ok(state) => (self.waiting_apps(&state).await, roster.silent(&state).map(|(machine, since)| (machine.name().clone(), since)).collect(), None),
                Err(failure) => (BTreeMap::new(), BTreeMap::new(), Some(Report::new(failure).to_string())),
            };
            let moved = enrollment.machines.keys().map(|machine| (machine.name().clone(), ControllerStatus { report: ControllerReport::Moved, requested: None }));
            let enrolled = roster.members.iter().map(|(machine, (member, received))| {
                let (report, standing) = match received {
                    None => (ControllerReport::Enrolled, None),
                    Some(Received::Unread) => (ControllerReport::Unread, None),
                    Some(Received::Read(at, heartbeat)) => {
                        let report = ControllerReport::Reported {
                            active: roster.is_recent(*at),
                            version: heartbeat.version.clone(),
                            last_seen: at.0,
                            refused: heartbeat.trial.as_ref().and_then(RefusedEngine::of),
                            failures: if let Role::Leader { failures, .. } = &heartbeat.role { failures.clone() } else { BTreeMap::new() },
                        };
                        (report, bundle.map(|bundle| Standing::new(bundle, heartbeat.bundle, heartbeat.trial.as_ref())))
                    }
                };
                let requested = enrollment.desired.as_ref().and_then(|update| Request::new(update, member, standing));
                (machine.name().clone(), ControllerStatus { report, requested })
            });
            Ok(Status { environment: self.name().clone(), leader, machines: moved.chain(enrolled).collect(), silent, unmet: unmet.unwrap_or_default(), waiting, unread })
        };
        self.run.bounded(reading).await
    }

    async fn waiting_apps(&self, state: &Snapshot) -> BTreeMap<Address, WaitingApp> {
        let reading = (!state.waiting.is_empty()).then(|| self.grants(Some(state)));
        let mut missing = OptionFuture::from(reading).await.map_or_default(|grants| grants.waiting(state));
        let has_failed = |task: &&Address| {
            let attempt = state.record(task).and_then(Record::open).and_then(Attempt::of);
            matches!(attempt, Some(Attempt::Started(run)) if run.exit.is_some())
        };
        let waiting = state.waiting.iter().map(|(app, WaitingVersion { request, refused, .. })| {
            let failed_tasks = refused.iter().flat_map(|refused| refused.reasons.keys()).filter(has_failed).cloned().collect();
            (app.clone(), WaitingApp { since: request.at, missing: missing.remove(app).unwrap_or_default(), refused: refused.clone(), failed_tasks })
        });
        waiting.collect()
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::state::controllers::{Duty, Failure, Settings, UnmetDemand};
