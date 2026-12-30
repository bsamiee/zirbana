use core::net::SocketAddr;
use core::num::NonZero;
use core::{fmt, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, nonpoison::Mutex};

use bytesize::ByteSize;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use oci_spec::image::Digest;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::overrides::{DataOwner, SchemaAuthority};
use zirbana::reference::{Address, Producer, Segment};
use zirbana_docker::progress::{Event, Observer};
use zirbana_managed_databases::servers::Copying;
use zirbana_monitoring::alerts::Resend;
use zirbana_object_storage::RestoreConditions;
use zirbana_postgres::schema::backfill::Batch;
use zirbana_postgres::schema::execution;
use zirbana_provisioning::graph::{Wait, waiting};

use super::Run;
use crate::errors::failure::Failure;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [EVENTS]

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Progress {
    Run {
        environment: Name,
        id: Uuid,
    },
    RunEvent {
        environment: Name,
        id: Uuid,
        #[serde(flatten)]
        event: RunEvent,
    },
    Takeover {
        environment: Name,
        id: Uuid,
    },
    Revision {
        revision: Option<String>,
    },
    Change {
        address: Address,
        phase: Phase,
    },
    Current {
        address: Address,
        current: Current,
    },
    Activity {
        address: Address,
        activity: Option<Activity>,
    },
    Output {
        address: Address,
        text: String,
    },
    Exception {
        address: Address,
        exception: Exception,
    },
    Written {
        address: Address,
        path: PathBuf,
    },
    Dashboard {
        #[schemars(with = "String")]
        url: Url,
    },
    Failed {
        failure: Failure<()>,
    },
    Settled,
    Resend(Resend),
    BucketRestore {
        address: Address,
        conditions: RestoreConditions,
    },
    ServerCopy {
        address: Address,
        source: String,
        copying: Copying,
        price: String,
    },
}

impl Progress {
    #[must_use]
    pub const fn is_live(&self) -> bool { matches!(self, Self::Activity { .. } | Self::Output { .. }) }

    pub(super) fn in_directory(self, directory: Option<&Path>) -> Self {
        match self {
            Self::Change { address, phase } => Self::Change { address, phase: phase.in_directory(directory) },
            Self::RunEvent { environment, id, event } => Self::RunEvent { environment, id, event: event.in_directory(directory) },
            Self::Failed { failure } => Self::Failed { failure: failure.in_directory(directory) },
            event => event,
        }
    }

    pub fn trace(&self) {
        match self {
            Self::Change { phase: Phase::Failed { .. }, .. }
            | Self::Current { current: Current::Exited { .. }, .. }
            | Self::Exception { .. }
            | Self::Failed { .. }
            | Self::Resend(_)
            | Self::BucketRestore { .. } => tracing::warn!(event = %self),
            Self::Run { .. }
            | Self::RunEvent { .. }
            | Self::Takeover { .. }
            | Self::Revision { .. }
            | Self::Change { .. }
            | Self::Current { .. }
            | Self::Written { .. }
            | Self::Dashboard { .. }
            | Self::Settled
            | Self::ServerCopy { .. } => tracing::info!(event = %self),
            Self::Activity { .. } | Self::Output { .. } => tracing::debug!(event = %self),
        }
    }
}

impl fmt::Display for Progress {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Run { environment, id } => write!(out, "run {id} in {environment}"),
            Self::RunEvent { event: RunEvent { attempt, address, phase, .. }, .. } => write!(out, "attempt {attempt} {address} {phase}"),
            Self::Takeover { environment, id } => write!(out, "run {id} in {environment} has no worker and waits for a controller"),
            Self::Revision { revision: Some(revision) } => write!(out, "attempts {revision}"),
            Self::Revision { revision: None } => out.write_str("attempts the current files"),
            Self::Change { address, phase } => write!(out, "{address} {phase}"),
            Self::Current { address, current } => write!(out, "{address} {current}"),
            Self::Activity { address, activity: Some(activity) } => write!(out, "{address} {activity}"),
            Self::Activity { address, activity: None } => write!(out, "{address} goes on"),
            Self::Output { address, text } => write!(out, "{address} | {text}"),
            Self::Exception { address, exception } => write!(out, "{address} {exception}"),
            Self::Written { address, path } => write!(out, "{address} wrote {}", path.display()),
            Self::Dashboard { url } => write!(out, "telemetry at {url}"),
            Self::Failed { failure } => write!(out, "failed: {}", failure.message),
            Self::Settled => out.write_str("settled"),
            Self::Resend(resend) => resend.fmt(out),
            Self::BucketRestore { address, conditions } => write!(out, "{address} {conditions}"),
            Self::ServerCopy { address, source, copying, price } =>
                write!(out, "{address} orders a temporary copy of {source}, on which its databases are sanitized. It is {copying}. A server of this size costs {price}"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunEvent {
    pub attempt: u64,
    pub sequence: u64,
    #[schemars(with = "String")]
    pub at: Timestamp,
    pub address: Address,
    pub phase: Phase,
}

impl RunEvent {
    pub(crate) fn in_directory(self, directory: Option<&Path>) -> Self { Self { phase: self.phase.in_directory(directory), ..self } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "AppException")]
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

impl fmt::Display for Exception {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { kind, message, place, trace, .. } = self;
        write!(out, "raised {}", kind.as_deref().unwrap_or("an exception"))?;
        message.iter().try_for_each(|message| write!(out, ": {message}"))?;
        place.iter().try_for_each(|place| write!(out, " in {place}"))?;
        trace.iter().try_for_each(|trace| write!(out, " {trace}"))
    }
}

// --- [PHASES]

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Phase {
    Preparing,
    Started { request: Uuid, resumed: bool },
    Waiting { needs: BTreeMap<Producer, Wait>, reason: Option<String>, retry_in: Option<Duration> },
    Submitted { object: Option<String> },
    Advanced { activity: Activity },
    Completed,
    Pending { reason: String },
    Failed { failure: Failure<()> },
    Withheld { needs: BTreeMap<Producer, Wait> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    Working,
    Waiting,
    Ended,
}

impl Phase {
    fn in_directory(self, directory: Option<&Path>) -> Self {
        match self {
            Self::Failed { failure } => Self::Failed { failure: failure.in_directory(directory) },
            phase => phase,
        }
    }

    pub(crate) const fn is_working(&self) -> bool { matches!(self.stage(), Stage::Working) }

    const fn stage(&self) -> Stage {
        match self {
            Self::Waiting { needs, .. } if !needs.is_empty() => Stage::Waiting,
            Self::Preparing | Self::Started { .. } | Self::Waiting { .. } | Self::Submitted { .. } | Self::Advanced { .. } => Stage::Working,
            Self::Completed | Self::Pending { .. } | Self::Failed { .. } | Self::Withheld { .. } => Stage::Ended,
        }
    }

    fn is_news(&self, earlier: Option<&Self>) -> bool {
        match (self, earlier) {
            (Self::Failed { failure }, Some(Self::Failed { failure: former })) => failure.message != former.message,
            (Self::Withheld { needs }, Some(Self::Withheld { needs: former })) => !needs.is_empty() && needs != former,
            (Self::Withheld { needs }, _) => !needs.is_empty(),
            (Self::Waiting { reason: Some(reason), .. }, Some(Self::Waiting { reason: former, .. })) => former.as_ref() != Some(reason),
            (Self::Pending { reason }, Some(Self::Pending { reason: former })) => reason != former,
            (Self::Waiting { reason: Some(_), .. } | Self::Pending { .. } | Self::Failed { .. }, _) => true,
            (Self::Preparing | Self::Started { .. } | Self::Waiting { .. } | Self::Submitted { .. } | Self::Advanced { .. } | Self::Completed, _) => false,
        }
    }
}

impl fmt::Display for Phase {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Preparing => out.write_str("prepares"),
            Self::Started { resumed: true, .. } => out.write_str("resumed"),
            Self::Started { resumed: false, .. } => out.write_str("started"),
            Self::Waiting { needs, reason, retry_in } => {
                match (reason, needs.first_key_value()) {
                    (Some(reason), _) => write!(out, "waits: {reason}"),
                    (None, Some(_)) => write!(out, "{}", waiting(needs)),
                    (None, None) => out.write_str("waits for the operation"),
                }?;
                retry_in.iter().try_for_each(|wait| write!(out, ", retries in {}s", wait.as_secs_f64()))
            }
            Self::Submitted { object: Some(object) } => write!(out, "ordered as {object}"),
            Self::Submitted { object: None } => out.write_str("ordered"),
            Self::Advanced { activity } => activity.fmt(out),
            Self::Completed => out.write_str("completed"),
            Self::Pending { reason } => write!(out, "stays open: {reason}"),
            Self::Failed { failure } => write!(out, "failed: {}", failure.message),
            Self::Withheld { needs } if !needs.is_empty() => write!(out, "withheld, as it {}", waiting(needs)),
            Self::Withheld { .. } => out.write_str("withheld"),
        }
    }
}

// --- [ACTIVITIES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Activity {
    pub step: String,
    pub transfer: Option<Transfer>,
    #[schemars(with = "String")]
    pub since: Timestamp,
}

impl Activity {
    pub(crate) fn is_news(&self, earlier: Option<&Self>, parts: u64) -> bool {
        let part = |activity: &Self| activity.transfer.and_then(|transfer| transfer.done_bytes.checked_mul(parts)?.checked_div(transfer.total_bytes?.get()));
        earlier.is_none_or(|former| former.step != self.step || part(former) != part(self))
    }
}

impl fmt::Display for Activity {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&self.step)?;
        self.transfer.iter().try_for_each(|transfer| write!(out, " {transfer}"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[expect(clippy::struct_field_names, reason = "Programs read both numbers from JSON, where only the name can hold the unit")]
pub struct Transfer {
    pub done_bytes: u64,
    pub total_bytes: Option<NonZero<u64>>,
}

impl fmt::Display for Transfer {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        ByteSize(self.done_bytes).fmt(out)?;
        self.total_bytes.iter().try_for_each(|total| write!(out, " of {}", ByteSize(total.get())))
    }
}

#[derive(Debug)]
struct RunningStep {
    id: String,
    parent: Option<String>,
    name: String,
    since: Timestamp,
    transfers: BTreeMap<String, Transfer>,
}

impl RunningStep {
    fn activity(&self) -> Activity {
        let done_bytes = self.transfers.values().map(|transfer| transfer.done_bytes).sum();
        let total_bytes = self.transfers.values().map(|transfer| transfer.total_bytes.map(NonZero::get)).sum::<Option<u64>>().and_then(NonZero::new);
        Activity { step: self.name.clone(), transfer: (!self.transfers.is_empty()).then_some(Transfer { done_bytes, total_bytes }), since: self.since }
    }
}

#[derive(Debug)]
pub struct Steps {
    address: Address,
    running: Vec<RunningStep>,
    reported: Option<(Activity, Timestamp)>,
}

impl Steps {
    #[must_use]
    pub const fn new(address: Address) -> Self { Self { address, running: Vec::new(), reported: None } }

    pub fn advance(&mut self, zirbana_docker::progress::Progress { step, event }: zirbana_docker::progress::Progress, at: Timestamp) -> Option<Progress> {
        const INTERVAL: SignedDuration = SignedDuration::from_millis(100);
        let transferring = step.parent.as_ref().filter(|parent| step.id == format!("{parent}/{}", step.name));
        let (is_step, id) = (transferring.is_none(), transferring.unwrap_or(&step.id));
        let mut transfers = self.running.iter_mut().filter(|running| running.id == *id).map(|running| &mut running.transfers);
        match event {
            Event::Started if is_step => self.running.push(RunningStep { id: step.id, parent: step.parent, name: step.name, since: at, transfers: BTreeMap::new() }),
            Event::Completed { .. } | Event::Failed { .. } if is_step => self.running.retain(|running| running.id != step.id && running.parent.as_ref() != Some(&step.id)),
            Event::Advanced { done, total } => transfers.for_each(|parts| _ = parts.insert(step.id.clone(), Transfer { done_bytes: done, total_bytes: total })),
            Event::Completed { .. } => {
                let part = transfers.find_map(|parts| parts.get_mut(&step.id));
                part.into_iter().for_each(|part| part.done_bytes = part.total_bytes.map_or(part.done_bytes, NonZero::get));
            }
            Event::Started | Event::Failed { .. } | Event::Output { .. } | Event::Warning { .. } => (),
        }
        let part = |whole: &RunningStep| self.running.iter().find(|running| running.parent.as_ref() == Some(&whole.id));
        let next = self.running.first().map(|whole| part(whole).unwrap_or(whole).activity());
        let is_due = match (&self.reported, &next) {
            (Some((reported, last)), Some(next)) => reported.step != next.step || reported != next && at.duration_since(*last) >= INTERVAL,
            (None, None) => false,
            (Some(_), None) | (None, Some(_)) => true,
        };
        is_due.then(|| {
            self.reported = next.clone().map(|activity| (activity, at));
            Progress::Activity { address: self.address.clone(), activity: next }
        })
    }
}

// --- [COMPONENTS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Current {
    #[default]
    Absent,
    Serving(Serving),
    External(External),
    Exited {
        #[schemars(with = "Option<String>")]
        source: Option<Digest>,
        status: Option<u32>,
        cause: Option<String>,
        output: Vec<String>,
        #[schemars(with = "String")]
        at: Timestamp,
    },
    Completed {
        #[schemars(with = "Option<String>")]
        source: Option<Digest>,
    },
}

impl Current {
    fn is_news(&self, earlier: &Self) -> bool {
        match (self, earlier) {
            (Self::Serving(serving), Self::Serving(former)) => Serving { since: former.since, ..serving.clone() } != *former,
            (Self::Absent | Self::Serving(_) | Self::External(_) | Self::Exited { .. } | Self::Completed { .. }, _) => self != earlier,
        }
    }
}

impl fmt::Display for Current {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Absent => out.write_str("is gone"),
            Self::Serving(Serving { ports, restarts, .. }) => {
                match ports.as_slice() {
                    [] => out.write_str("ready"),
                    ports => write!(out, "ready at {}", ports.iter().format(", ")),
                }?;
                NonZero::new(*restarts).iter().try_for_each(|restarts| write!(out, ", restarts: {restarts}"))
            }
            Self::External(external) => external.fmt(out),
            Self::Exited { status, cause, output, .. } => {
                out.write_str("exited")?;
                status.iter().try_for_each(|status| write!(out, " with status {status}"))?;
                cause.iter().try_for_each(|cause| write!(out, ", {cause}"))?;
                indented(output).fmt(out)
            }
            Self::Completed { .. } => out.write_str("completed"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Serving {
    #[schemars(with = "Option<String>")]
    pub source: Option<Digest>,
    pub container: Option<String>,
    pub ports: Vec<Published>,
    pub restarts: u32,
    #[schemars(with = "String")]
    pub since: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Published {
    pub port: NonZero<u16>,
    pub host: SocketAddr,
    #[schemars(with = "Option<String>")]
    pub url: Option<Url>,
}

impl fmt::Display for Published {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.url {
            Some(url) => write!(out, "{url}"),
            None => write!(out, "{} for port {}", self.host, self.port),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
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
        write!(out, "uses `{endpoint}`")?;
        login.iter().try_for_each(|login| write!(out, " as `{login}`"))?;
        write!(out, ", data of `{owner}`")?;
        account.iter().try_for_each(|account| write!(out, " in {account}"))?;
        match (schema, changes.as_slice()) {
            (None, _) => Ok(()),
            (Some(SchemaAuthority::Read), _) => out.write_str(", whose schema stays as it is"),
            (Some(SchemaAuthority::Reconcile), []) => out.write_str(", whose schema the app declares"),
            (Some(SchemaAuthority::Reconcile), changes) => write!(out, ", and changes its schema: {}", changes.iter().format("; ")),
        }?;
        denied_prefix.iter().try_for_each(|prefix| match prefix.as_str() {
            "" => out.write_str("\nits login may not use every key. State as `prefix` which ones it may"),
            prefix => write!(out, "\nits login may not use keys that begin with `{prefix}`. State as `prefix` which ones it may, or have its owner allow these"),
        })?;
        refused.values().try_for_each(|refusal| write!(out, "\n{refusal}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("account `{name}`{}", if *is_confirmed { "" } else { " (not confirmed)" })]
pub struct Account {
    pub name: String,
    pub is_confirmed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Component {
    pub current: Current,
    pub update: Option<Phase>,
    pub activity: Option<Activity>,
    pub exception: Option<Exception>,
    #[schemars(with = "String")]
    pub since: Timestamp,
    #[serde(skip)]
    has_failed: bool,
}

impl Component {
    fn exists(&self) -> bool { self.update.is_some() || self.current != Current::Absent }

    const fn absent(since: Timestamp) -> Self { Self { current: Current::Absent, update: None, activity: None, exception: None, since, has_failed: false } }
}

// --- [SESSIONS]

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct Session {
    pub revision: Option<String>,
    pub settled: bool,
    pub components: BTreeMap<Address, Component>,
    pub files: BTreeSet<PathBuf>,
    #[schemars(with = "Option<String>")]
    pub telemetry: Option<Url>,
    pub failure: Option<Failure<()>>,
    #[serde(skip)]
    has_failed: bool,
}

impl fmt::Display for Session {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.components.iter().try_for_each(|(address, component)| writeln!(out, "{address} {}", component.current))?;
        self.failure.iter().try_for_each(|failure| writeln!(out, "failed: {}", failure.message))
    }
}

impl Session {
    pub fn activities(&self) -> impl Iterator<Item = (&Address, Activity)> {
        let underway = self.components.iter().filter_map(|(address, component)| Some((component.update.as_ref()?, address, component)));
        let ordered = underway.filter(|(phase, ..)| phase.stage() != Stage::Ended).sorted_by_key(|(phase, ..)| phase.stage());
        ordered.map(|(phase, address, Component { activity, since, .. })| (address, activity.clone().unwrap_or_else(|| Activity { step: phase.to_string(), transfer: None, since: *since })))
    }

    pub fn apply(&mut self, event: &Progress, at: Timestamp) -> Option<String> {
        match event {
            Progress::Revision { revision } => {
                (self.revision, self.settled, self.failure) = (revision.clone(), false, None);
                None
            }
            Progress::Change { address, phase } => {
                self.settled = false;
                self.updated(address, phase, at, SignedDuration::from_secs(1))
            }
            Progress::RunEvent { event: RunEvent { address, phase, at: recorded, .. }, .. } => self.updated(address, phase, *recorded, SignedDuration::ZERO),
            Progress::Current { address, current } => self.replaced(address, current, at),
            Progress::Activity { address, activity } => {
                self.advanced(address, activity.as_ref(), at);
                None
            }
            Progress::Exception { address, exception } => {
                let component = self.components.entry(address.clone()).or_insert_with(|| Component::absent(at));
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
                (self.failure.is_none() && core::mem::take(&mut self.has_failed)).then(|| "recovered".to_owned())
            }
            Progress::Run { .. } | Progress::Takeover { .. } | Progress::Resend(_) | Progress::BucketRestore { .. } | Progress::ServerCopy { .. } => Some(event.to_string()),
            Progress::Output { .. } => None,
        }
    }

    fn updated(&mut self, address: &Address, phase: &Phase, at: Timestamp, shortest: SignedDuration) -> Option<String> {
        let earlier = self.components.remove(address).unwrap_or_else(|| Component::absent(at));
        let took = at.duration_since(earlier.since);
        let (next, line) = match phase {
            Phase::Advanced { activity } => {
                const TENTHS: u64 = 10;
                let line = activity.is_news(earlier.activity.as_ref(), TENTHS).then(|| format!("{address} {activity}"));
                let update = earlier.update.filter(|former| former.is_working() && !matches!(former, Phase::Waiting { .. })).unwrap_or(Phase::Preparing);
                (Component { update: Some(update), activity: Some(activity.clone()), ..earlier }, line)
            }
            Phase::Completed => {
                let has_worked = earlier.update.as_ref().is_some_and(|former| former.stage() == Stage::Working);
                let line = match earlier.current {
                    Current::Absent if has_worked && took >= shortest => Some(format!("{address} completed in {:#}", SignedDuration::from_secs(took.as_secs()))),
                    _ => earlier.has_failed.then(|| format!("{address} recovered")),
                };
                (Component { update: None, activity: None, since: at, has_failed: false, ..earlier }, line)
            }
            phase => {
                let is_serving = |component: &Component| matches!(component.current, Current::Serving(_));
                let serves_on = match address.segments() {
                    [app @ Segment::App(_), Segment::Artifacts] => self.components.iter().any(|(process, component)| process.root() == app && is_serving(component)),
                    _ => is_serving(&earlier),
                };
                let kept = if serves_on { ". Its last ready version serves on" } else { "" };
                let line = phase.is_news(earlier.update.as_ref()).then(|| format!("{address} {phase}{kept}"));
                let since = earlier.update.as_ref().filter(|former| former.stage() == phase.stage()).map_or(at, |_| earlier.since);
                let activity = earlier.activity.filter(|_| phase.stage() == Stage::Working);
                let has_failed = earlier.has_failed || matches!(phase, Phase::Failed { .. });
                (Component { current: earlier.current, update: Some(phase.clone()), activity, exception: earlier.exception, since, has_failed }, line)
            }
        };
        self.components.extend(next.exists().then(|| (address.clone(), next)));
        line
    }

    fn replaced(&mut self, address: &Address, current: &Current, at: Timestamp) -> Option<String> {
        let earlier = self.components.remove(address).unwrap_or_else(|| Component::absent(at));
        let line = match (current, &earlier.current) {
            (Current::Exited { output, at: ended, .. }, Current::Exited { at: former, .. }) if ended == former =>
                (!output.is_empty() && *current != earlier.current).then(|| format!("{address} last wrote{}", indented(output))),
            (Current::Absent | Current::Serving(_) | Current::External(_) | Current::Exited { .. } | Current::Completed { .. }, _) =>
                current.is_news(&earlier.current).then(|| format!("{address} {current}")),
        };
        let has_failed = earlier.has_failed && (line.is_none() || matches!(current, Current::Exited { .. }));
        let current = if current.is_news(&earlier.current) { current.clone() } else { earlier.current };
        let next = Component { current, has_failed, ..earlier };
        self.components.extend(next.exists().then(|| (address.clone(), next)));
        line
    }

    fn advanced(&mut self, address: &Address, activity: Option<&Activity>, at: Timestamp) {
        match activity {
            None => self.components.get_mut(address).into_iter().for_each(|component| component.activity = None),
            Some(activity) => {
                let component = self.components.entry(address.clone()).or_insert_with(|| Component::absent(at));
                component.update.get_or_insert(Phase::Preparing);
                component.activity = Some(activity.clone());
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn indented(lines: &[String]) -> impl fmt::Display { fmt::from_fn(|out| lines.iter().try_for_each(|line| write!(out, "\n  {line}"))) }

impl Run {
    pub(crate) fn doing(&self, address: &Address, step: impl fmt::Display) {
        let activity = Activity { step: step.to_string(), transfer: None, since: Timestamp::now() };
        self.progressed(Progress::Activity { address: address.clone(), activity: Some(activity) });
    }

    #[must_use]
    pub(crate) fn observer(&self, address: &Address) -> Observer {
        let (progress, steps) = (self.progress.clone(), Mutex::new(Steps::new(address.clone())));
        Arc::new(move |report| {
            if let Event::Warning { text, url } = &report.event {
                tracing::warn!(step = report.step.name, url, "{text}");
            }
            let changed = steps.lock().advance(report, Timestamp::now());
            changed.into_iter().for_each(|event| progress(event));
        })
    }

    pub(crate) fn schema_observer(&self, address: &Address) -> impl Fn(execution::Progress<'_>) + Send + Sync + use<> {
        let (observer, progress, address) = (self.observer(address), Arc::clone(&self.progress), address.clone());
        move |execution::Progress { step, position, total, event }: execution::Progress<'_>| {
            let id = step.to_string();
            let name = format!("{position} of {total}: {}", id.lines().next().unwrap_or_default());
            let advance = |event| observer(zirbana_docker::progress::Progress { step: zirbana_docker::progress::Step { id, name, parent: None }, event });
            let wait = |reason| progress(Progress::Change { address: address.clone(), phase: Phase::Waiting { needs: BTreeMap::new(), reason: Some(reason), retry_in: None } });
            match event {
                execution::Event::Started => advance(Event::Started),
                execution::Event::Batch(Batch::Filled { read_bytes, total_bytes, .. }) => advance(Event::Advanced { done: *read_bytes, total: NonZero::new(*total_bytes) }),
                execution::Event::Batch(Batch::Waiting(obstruction)) => wait(obstruction.to_string()),
                execution::Event::Batch(Batch::Complete) => (),
                execution::Event::Blocked(sessions) => wait(format!("held up by {}", sessions.iter().format("; "))),
                execution::Event::Completed => advance(Event::Completed { cached: false }),
            }
        }
    }

    #[must_use]
    pub fn with_terminal<Guard: Send + 'static>(self, release: impl Fn() -> Guard + Send + Sync + 'static) -> Self {
        let release = move || -> Box<dyn Send> { Box::new(release()) };
        Self { terminal: Some(Arc::new(release)), ..self }
    }

    pub(crate) fn foreground(&self) -> Option<Box<dyn Send>> { self.terminal.as_ref().map(|release| release()) }
}
