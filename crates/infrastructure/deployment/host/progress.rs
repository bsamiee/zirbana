use core::mem::{discriminant, take};
use core::net::SocketAddr;
use core::num::NonZero;
use core::{fmt, time::Duration};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, nonpoison::Mutex};

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use oci_spec::image::Digest;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;
use zirbana::errors::prefixed;
use zirbana::names::Name;
use zirbana::overrides::{DataOwner, SchemaAuthority};
use zirbana::reference::{Address, Producer, Segment};
use zirbana_docker::containers::Container;
use zirbana_docker::progress::{Activity, Event, Observer, Step, Steps};
use zirbana_managed_databases::servers::Copying;
use zirbana_monitoring::alerts::Resend;
use zirbana_object_storage::RestoreConditions;
use zirbana_postgres::schema::backfill::Batch;
use zirbana_postgres::schema::execution;
use zirbana_provisioning::graph::{Wait, waiting};

use super::Run;
use crate::errors::failure::{Failure, report};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [EVENTS]

#[report(Clone, derive_more::Display)]
#[serde(tag = "kind")]
pub enum Progress {
    #[display("run {id} in {environment}")]
    Run { environment: Name, id: Uuid },
    #[display("attempt {} {} {}", event.attempt, event.address, event.phase)]
    RunEvent {
        environment: Name,
        id: Uuid,
        #[serde(flatten)]
        event: RunEvent,
    },
    #[display("run {id} in {environment} has no worker and waits for a controller")]
    Takeover { environment: Name, id: Uuid },
    #[display("attempts {}", revision.as_deref().unwrap_or("the current files"))]
    Revision { revision: Option<String> },
    #[display("{address} {phase}")]
    Change { address: Address, phase: Phase },
    #[display("{address} {current}")]
    Current { address: Address, current: Current },
    #[display("{address} | {text}")]
    Output { address: Address, text: String },
    #[display("{address} {exception}")]
    Exception { address: Address, exception: Exception },
    #[display("{address} wrote {}", path.display())]
    Written { address: Address, path: PathBuf },
    #[display("telemetry at {url}")]
    Dashboard {
        #[schemars(with = "String")]
        url: Url,
    },
    #[display("failed: {}", failure.message)]
    Failed { failure: Failure },
    #[display("settled")]
    Settled,
    #[display("{_0}")]
    Resend(Resend),
    #[display("{address} {conditions}")]
    BucketRestore { address: Address, conditions: RestoreConditions },
    #[display("{address} orders a temporary copy of {source}, on which its databases are sanitized. It is {copying}. A server of this size costs {price}")]
    ServerCopy { address: Address, source: String, copying: Copying, price: String },
}

impl Progress {
    pub const fn is_live(&self) -> bool { matches!(self, Self::Change { phase: Phase::Advanced { .. }, .. } | Self::Output { .. }) }

    pub fn trace(&self) {
        match self {
            Self::Change { phase: Phase::Failed { .. }, .. }
            | Self::Current { current: Current::Exited { .. }, .. }
            | Self::Exception { .. }
            | Self::Failed { .. }
            | Self::Resend(_)
            | Self::BucketRestore { .. } => tracing::warn!(event = %self),
            event if event.is_live() => tracing::debug!(%event),
            event => tracing::info!(%event),
        }
    }
}

#[report(Clone)]
pub struct RunEvent {
    pub attempt: u64,
    pub sequence: u64,
    #[schemars(with = "String")]
    pub at: Timestamp,
    pub address: Address,
    pub phase: Phase,
}

impl RunEvent {
    pub(crate) fn in_directory(self, directory: Option<&Path>) -> Self {
        let Phase::Failed { failure } = self.phase else { return self };
        Self { phase: Phase::Failed { failure: failure.in_directory(directory) }, ..self }
    }
}

#[report(Clone, PartialEq, Eq, derive_more::Display)]
#[schemars(rename = "AppException")]
#[display("raised {}{}{}{}", kind.as_deref().unwrap_or("an exception"), prefixed(": ", message.as_ref()), prefixed(" in ", place.as_ref()), prefixed(" ", trace.as_ref()))]
pub struct Exception {
    pub kind: Option<String>,
    pub message: Option<String>,
    pub place: Option<String>,
    #[schemars(with = "String")]
    pub at: Timestamp,
    #[schemars(with = "Option<String>")]
    pub trace: Option<Url>,
}

impl Exception {
    fn is_news(&self, earlier: Option<&Self>) -> bool { earlier.is_none_or(|former| self.trace.is_none() || self.trace != former.trace || self.kind.is_some() && former.kind.is_none()) }
}

// --- [PHASES]

#[report(Clone, derive_more::Display)]
#[serde(tag = "status")]
pub enum Phase {
    #[display("prepares")]
    Preparing,
    #[display("{}", if *resumed { "resumed" } else { "started" })]
    Started { request: Uuid, resumed: bool },
    #[display(
        "{}{}",
        match (reason, needs.is_empty()) {
            (Some(reason), _) => format!("waits: {reason}"),
            (None, false) => waiting(needs).to_string(),
            (None, true) => "waits for the operation".to_owned(),
        },
        prefixed(", retries in ", retry_in.map(|wait| format!("{}s", wait.as_secs_f64())))
    )]
    Waiting { needs: BTreeMap<Producer, Wait>, reason: Option<String>, retry_in: Option<Duration> },
    #[display("ordered{}", prefixed(" as ", object.as_ref()))]
    Submitted { object: Option<String> },
    #[display("{}", activity.as_ref().map_or_else(|| "goes on".to_owned(), ToString::to_string))]
    Advanced { activity: Option<Activity> },
    #[display("completed")]
    Completed,
    #[display("stays open: {reason}")]
    Pending { reason: String },
    #[display("failed: {}", failure.message)]
    Failed { failure: Failure },
    #[display("withheld{}", prefixed(", as it ", (!needs.is_empty()).then(|| waiting(needs))))]
    Withheld { needs: BTreeMap<Producer, Wait> },
}

impl Phase {
    pub(crate) const fn is_working(&self) -> bool { matches!(self.stage(), Stage::Working) }

    const fn stage(&self) -> Stage {
        match self {
            Self::Waiting { needs, .. } if !needs.is_empty() => Stage::Waiting,
            Self::Preparing | Self::Started { .. } | Self::Waiting { .. } | Self::Submitted { .. } | Self::Advanced { .. } => Stage::Working,
            Self::Completed | Self::Pending { .. } | Self::Failed { .. } | Self::Withheld { .. } => Stage::Ended,
        }
    }

    fn message(&self) -> Option<Cow<'_, str>> {
        match self {
            Self::Advanced { activity } => activity.as_ref().map(|activity| format!("{:?}", activity.position(10)).into()),
            Self::Waiting { reason, .. } => reason.as_deref().map(Cow::Borrowed),
            Self::Pending { reason } => Some(reason.into()),
            Self::Failed { failure } => Some((&failure.message).into()),
            Self::Withheld { needs } => (!needs.is_empty()).then(|| waiting(needs).to_string().into()),
            Self::Preparing | Self::Started { .. } | Self::Submitted { .. } | Self::Completed => None,
        }
    }

    fn is_news(&self, earlier: Option<&Self>) -> bool {
        let message = self.message();
        message.is_some() && earlier.is_none_or(|former| discriminant(former) != discriminant(self) || former.message() != message)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    Working,
    Waiting,
    Ended,
}

// --- [COMPONENTS]

#[report(Clone, PartialEq, Eq, derive_more::Display)]
#[serde(tag = "state")]
pub enum Current {
    #[display("is gone")]
    Absent,
    #[display("{_0}")]
    Serving(Serving),
    #[display("{_0}")]
    External(External),
    #[display("exited{}{}{}", prefixed(" with status ", *status), prefixed(", ", cause.as_ref()), output.iter().format_with("", |line, out| out(&format_args!("\n  {line}"))))]
    Exited {
        #[schemars(with = "Option<String>")]
        source: Option<Digest>,
        status: Option<u32>,
        cause: Option<String>,
        output: Vec<String>,
        #[schemars(with = "String")]
        at: Timestamp,
    },
    #[display("completed")]
    Completed {
        #[schemars(with = "Option<String>")]
        source: Option<Digest>,
    },
}

#[report(Clone, PartialEq, Eq, derive_more::Display)]
#[display("ready{}{}", prefixed(" at ", (!ports.is_empty()).then(|| ports.iter().format(", "))), prefixed(", restarts: ", NonZero::new(*restarts)))]
pub struct Serving {
    #[schemars(with = "Option<String>")]
    pub source: Option<Digest>,
    pub container: Option<String>,
    pub ports: Vec<Published>,
    pub restarts: u32,
}

impl From<&Container> for Serving {
    fn from(held: &Container) -> Self { Self { source: None, container: Some(held.id.clone()), ports: Vec::new(), restarts: u32::try_from(held.restarts).unwrap_or(u32::MAX) } }
}

#[report(Clone, PartialEq, Eq, derive_more::Display)]
#[display("{}", url.as_ref().map_or_else(|| format!("{host} for port {port}"), ToString::to_string))]
pub struct Published {
    pub port: NonZero<u16>,
    pub host: SocketAddr,
    #[schemars(with = "Option<String>")]
    pub url: Option<Url>,
}

#[report(Clone, PartialEq, Eq)]
pub struct External {
    pub endpoint: String,
    pub login: Option<String>,
    pub owner: DataOwner,
    pub account: Option<Account>,
    pub schema: Option<SchemaAuthority>,
    pub changes: Vec<String>,
    pub denied_prefix: Option<String>,
    pub refused: BTreeMap<Address, String>,
}

impl fmt::Display for External {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { endpoint, login, owner, account, schema, changes, denied_prefix, refused } = self;
        let schema = schema.as_ref().map(|authority| match (authority, changes.as_slice()) {
            (SchemaAuthority::Read, _) => "whose schema stays as it is".to_owned(),
            (SchemaAuthority::Reconcile, []) => "whose schema the app declares".to_owned(),
            (SchemaAuthority::Reconcile, changes) => format!("and changes its schema: {}", changes.iter().format("; ")),
        });
        let login = prefixed(" as ", login.as_ref().map(|login| format!("`{login}`")));
        write!(out, "uses `{endpoint}`{login}, data of `{owner}`{}{}", prefixed(" in ", account.as_ref()), prefixed(", ", schema))?;
        denied_prefix.iter().try_for_each(|prefix| match prefix.as_str() {
            "" => out.write_str("\nits login may not use every key. State as `prefix` which ones it may"),
            prefix => write!(out, "\nits login may not use keys that begin with `{prefix}`. State as `prefix` which ones it may, or have its owner allow these"),
        })?;
        refused.values().try_for_each(|refusal| write!(out, "\n{refusal}"))
    }
}

#[report(Clone, PartialEq, Eq, derive_more::Display)]
#[display("account `{name}`{}", if *is_confirmed { "" } else { " (not confirmed)" })]
pub struct Account {
    pub name: String,
    pub is_confirmed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Component {
    pub current: Current = Current::Absent,
    #[schemars(with = "String")]
    pub since: Timestamp,
    pub update: Option<ComponentUpdate> = None,
    pub exception: Option<Exception> = None,
    #[serde(skip)]
    has_failed: bool = false,
}

#[report(Clone)]
pub struct ComponentUpdate {
    #[serde(flatten)]
    pub phase: Phase,
    #[schemars(with = "String")]
    pub since: Timestamp,
}

// --- [SESSIONS]

#[report(Clone, Default)]
pub struct Session {
    pub revision: Option<String>,
    pub settled: bool,
    pub components: BTreeMap<Address, Component>,
    pub files: BTreeSet<PathBuf>,
    #[schemars(with = "Option<String>")]
    pub telemetry: Option<Url>,
    pub failure: Option<Failure>,
    #[serde(skip)]
    has_failed: bool,
}

impl Session {
    pub fn activities(&self) -> impl Iterator<Item = (&Address, Activity)> {
        let underway = self.components.iter().filter_map(|(address, component)| Some((address, component.update.as_ref()?)));
        let ordered = underway.filter(|(_, update)| update.phase.stage() != Stage::Ended).sorted_by_key(|(_, update)| update.phase.stage());
        ordered.map(|(address, ComponentUpdate { phase, since })| {
            let named = if let Phase::Advanced { activity } = phase { activity.clone() } else { None };
            (address, named.unwrap_or_else(|| Activity { step: phase.to_string(), transfer: None, since: *since }))
        })
    }

    pub fn apply(&mut self, event: &Progress, at: Timestamp) -> Option<String> {
        match event {
            Progress::Revision { revision } => {
                (self.revision, self.settled, self.failure) = (revision.clone(), false, None);
                None
            }
            Progress::Change { address, phase } => {
                self.settled &= event.is_live();
                self.updated(address, phase, at, SignedDuration::from_secs(1)).filter(|_| !event.is_live())
            }
            Progress::RunEvent { event: RunEvent { address, phase, at: recorded, .. }, .. } => self.updated(address, phase, *recorded, SignedDuration::ZERO),
            Progress::Current { address, current } => self.replaced(address, current, at),
            Progress::Exception { address, exception } => {
                let component = self.components.entry(address.clone()).or_insert(Component { since: at, .. });
                exception.is_news(component.exception.as_ref()).then(|| {
                    component.exception = Some(exception.clone());
                    event.to_string()
                })
            }
            Progress::Written { path, .. } => self.files.insert(path.clone()).then(|| event.to_string()),
            Progress::Dashboard { url } => (self.telemetry.replace(url.clone()).as_ref() != Some(url)).then(|| event.to_string()),
            Progress::Failed { failure } => {
                let earlier = self.failure.replace(failure.clone());
                self.has_failed = true;
                earlier.is_none_or(|former| former.message != failure.message).then(|| event.to_string())
            }
            Progress::Settled => {
                self.settled = true;
                (self.failure.is_none() && take(&mut self.has_failed)).then(|| "recovered".to_owned())
            }
            Progress::Run { .. } | Progress::Takeover { .. } | Progress::Resend(_) | Progress::BucketRestore { .. } | Progress::ServerCopy { .. } => Some(event.to_string()),
            Progress::Output { .. } => None,
        }
    }

    fn updated(&mut self, address: &Address, phase: &Phase, at: Timestamp, shortest: SignedDuration) -> Option<String> {
        let is_serving = |component: &Component| matches!(component.current, Current::Serving(_));
        let serves_on = match address.segments() {
            [app @ Segment::App(_), Segment::Artifacts] => self.components.iter().any(|(process, component)| process.root() == app && is_serving(component)),
            _ => self.components.get(address).is_some_and(is_serving),
        };
        self.revise(address, at, |earlier| {
            let former = earlier.update.as_ref();
            let is_late = |activity: Option<&Activity>| former.map_or(activity.is_none(), |former| former.phase.stage() == Stage::Ended);
            let (update, line) = match phase {
                Phase::Advanced { activity } if is_late(activity.as_ref()) => return (earlier, None),
                Phase::Completed => {
                    let worked = former.filter(|former| earlier.current == Current::Absent && former.phase.stage() == Stage::Working).map(|former| at.duration_since(former.since));
                    let line = worked.filter(|took| *took >= shortest).map(|took| format!("completed in {:#}", SignedDuration::from_secs(took.as_secs())));
                    (None, line.or_else(|| earlier.has_failed.then(|| "recovered".to_owned())))
                }
                phase => {
                    let kept = if serves_on && !matches!(phase, Phase::Advanced { .. }) { ". Its last ready version serves on" } else { "" };
                    let line = phase.is_news(former.map(|former| &former.phase)).then(|| format!("{phase}{kept}"));
                    let since = former.filter(|former| former.phase.stage() == phase.stage()).map_or(at, |former| former.since);
                    (Some(ComponentUpdate { phase: phase.clone(), since }), line)
                }
            };
            let has_failed = update.is_some() && (earlier.has_failed || matches!(phase, Phase::Failed { .. }));
            (Component { update, has_failed, ..earlier }, line)
        })
    }

    fn replaced(&mut self, address: &Address, current: &Current, at: Timestamp) -> Option<String> {
        self.revise(address, at, |earlier| {
            if *current == earlier.current {
                return (earlier, None);
            }
            let has_failed = earlier.has_failed && matches!(current, Current::Exited { .. });
            (Component { current: current.clone(), since: at, has_failed, ..earlier }, Some(current.to_string()))
        })
    }

    fn revise(&mut self, address: &Address, at: Timestamp, revision: impl FnOnce(Component) -> (Component, Option<String>)) -> Option<String> {
        let (component, line) = revision(self.components.remove(address).unwrap_or(Component { since: at, .. }));
        let exists = component.update.is_some() || component.current != Current::Absent;
        self.components.extend(exists.then(|| (address.clone(), component)));
        line.map(|line| format!("{address} {line}"))
    }
}

impl fmt::Display for Session {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.components.iter().try_for_each(|(address, component)| writeln!(out, "{address} {}", component.current))?;
        self.failure.iter().try_for_each(|failure| writeln!(out, "failed: {}", failure.message))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Run {
    pub fn with_terminal<Guard: Send + 'static>(self, release: impl Fn() -> Guard + Send + Sync + 'static) -> Self {
        let release = move || -> Box<dyn Send> { Box::new(release()) };
        Self { terminal: Some(Arc::new(release)), ..self }
    }

    pub(crate) fn doing(&self, address: &Address, step: impl fmt::Display) {
        let activity = Activity { step: step.to_string(), transfer: None, since: Timestamp::now() };
        self.progressed(Progress::Change { address: address.clone(), phase: Phase::Advanced { activity: Some(activity) } });
    }

    pub(crate) fn observer(&self, address: &Address) -> Observer {
        let (progress, address, steps) = (self.progress.clone(), address.clone(), Mutex::<Steps>::default());
        Arc::new(move |report| {
            if let Event::Warning { text, url } = &report.event {
                tracing::warn!(step = report.step.name, url, "{text}");
            }
            let changed = {
                let mut steps = steps.lock();
                steps.advance(report, Timestamp::now()).then(|| steps.activity().cloned())
            };
            changed.into_iter().for_each(|activity| progress(Progress::Change { address: address.clone(), phase: Phase::Advanced { activity } }));
        })
    }

    pub(crate) fn schema_observer(&self, address: &Address) -> impl Fn(execution::Progress<'_>) + Send + Sync + use<> {
        let (observer, progress, address) = (self.observer(address), Arc::clone(&self.progress), address.clone());
        move |execution::Progress { step, position, total, event }: execution::Progress<'_>| {
            let id = step.to_string();
            let name = format!("{position} of {total}: {}", id.lines().next().unwrap_or_default());
            let advance = |event| observer(zirbana_docker::progress::Progress { step: Step { id, name, parent: None }, event });
            let wait = |reason| progress(Progress::Change { address: address.clone(), phase: Phase::Waiting { needs: BTreeMap::new(), reason: Some(reason), retry_in: None } });
            match event {
                execution::Event::Started => advance(Event::Started),
                execution::Event::Batch(Batch::Filled { read_bytes, total_bytes, .. }) => advance(Event::Advanced { done: *read_bytes, total: NonZero::new(*total_bytes) }),
                execution::Event::Batch(Batch::Waiting(obstruction)) => wait(obstruction.to_string()),
                execution::Event::Blocked(sessions) => wait(format!("held up by {}", sessions.iter().format("; "))),
                execution::Event::Completed => advance(Event::Completed { cached: false }),
            }
        }
    }

    pub(crate) fn foreground(&self) -> Option<Box<dyn Send>> { self.terminal.as_ref().map(|release| release()) }
}
