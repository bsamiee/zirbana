use core::fmt::Display;
use core::str::FromStr;

use async_trait::async_trait;
use itertools::Itertools;
use jiff::Timestamp;
use schemars::{JsonSchema, Schema};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_with::DeserializeFromStr;
use tokio::io::AsyncWrite;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana_terminal::process::ExitStatus;

use self::access::{Connect, Exec, Logs};
use self::backups::{BackupCreate, BackupList, BackupRemove, BackupRestore, BackupTest};
use self::daemons::{Daemon, DaemonAction};
use self::databases::Reindex;
use self::development::{Config, Generate, Prune, Rebind, Up};
use self::releases::{Apply, Delivery, Destroy, Plan, Repeat, Rollback};
use self::state::{Adopt, Inspect, Move, Repair, Revisions, Settle, Share, Unlock};
use self::telemetry::{Cost, Evaluation, Metrics, Probe, Query, ReleaseImport, Retention, Thresholds};
use crate::disclosure::Printable;
use crate::host::{Host, Run};
use crate::retirement::Selection;
use crate::{Cancel, Definition, DeploymentError};

// --- [MODULES] -------------------------------------------------------------------------

pub mod access;
pub mod backups;
pub mod daemons;
pub mod databases;
pub mod development;
pub mod releases;
pub mod state;
pub mod telemetry;

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Operation: clap::Args + DeserializeOwned + JsonSchema + 'static {
    const NAME: &'static str;
    const ABOUT: &'static str;
    const EFFECT: Effect;
}

#[async_trait(?Send)]
pub trait Request: Operation {
    const ANSWERS: Answers = Answers::Once;

    async fn answer(self, run: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError>;
}

#[async_trait(?Send)]
pub trait Command: Operation {
    async fn attach(self, run: &Run, host: &Host) -> Result<ExitStatus, DeploymentError>;

    async fn capture(self, run: &Run, host: &Host, streams: Streams<'_>) -> Result<Result<ExitStatus, Cancel>, DeploymentError>;
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("{command} {environment}{}", selection.iter().format(""))]
pub struct Advice {
    pub command: &'static str,
    pub environment: Name,
    pub selection: Option<Selection>,
}

impl Advice {
    pub(crate) const fn of<O: Operation>(environment: Name) -> Self { Self { command: O::NAME, environment, selection: None } }
}

#[derive(Debug, Clone, Copy)]
pub enum Answers {
    Once,
    Stated(fn() -> Schema),
    Each,
    Held,
}

#[derive(derive_more::Debug)]
#[debug("Streams")]
pub struct Streams<'run> {
    pub stdout: &'run mut (dyn AsyncWrite + Unpin),
    pub stderr: &'run mut (dyn AsyncWrite + Unpin),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Read,
    ReadLocal,
    Create,
    Change,
    Replace,
    Run,
}

impl Effect {
    #[must_use]
    pub const fn is_read(self) -> bool { matches!(self, Self::Read | Self::ReadLocal) }
}

pub trait Visitor {
    fn request<R: Request>(&mut self);

    fn command<C: Command>(&mut self);
}

pub trait Answer: erased_serde::Serialize + Display + Printable {}

impl<T: Serialize + Display + Printable> Answer for T {}

erased_serde::serialize_trait_object!(Answer);

pub trait Reply {
    fn send(&mut self, value: &dyn Answer) -> Result<(), DeploymentError>;
}

impl dyn Reply + '_ {
    pub(crate) fn send_partial<T: Answer, F: IntoIterator<Item = DeploymentError>>(&mut self, value: T, failures: impl FnOnce(T) -> F) -> Result<(), DeploymentError> {
        let sent = self.send(&value).err();
        DeploymentError::all(sent.into_iter().chain(failures(value)))
    }
}

#[derive(Debug, Clone, Copy, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String", description = "An RFC 3339 timestamp or Unix seconds")]
pub struct Moment(pub Timestamp);

impl FromStr for Moment {
    type Err = jiff::Error;

    fn from_str(text: &str) -> Result<Self, Self::Err> { text.parse::<i64>().map_or_else(|_| text.parse(), Timestamp::from_second).map(Self) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn defined<T>(run: &Run, host: &Host, work: impl AsyncFnOnce(&Run, &Definition) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let definition = Definition::load(run, host).await?;
    let worked = run.within(definition.document().timeout).connected(async |lifetime| work(lifetime, &definition).await).await;
    worked.map_err(|error| definition.with_source(error))
}

async fn declared<T>(lifetime: &Run, host: &Host, environment: Option<&Name>, work: impl AsyncFnOnce(&Run, &Document) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let answered = defined(lifetime, host, async |run, definition| work(run, definition.document()).await).await;
    answered.map_err(|error| error.within(environment.cloned()))
}

// --- [COMPOSITION] ---------------------------------------------------------------------

macro_rules! operations {
    (
        commands { $($command:literal $runs:ident $words:ty, $does:literal;)+ }
        requests { $($name:literal $effect:ident $arguments:ty => $answer:path, $about:literal $(, $answers:expr)?;)+ }
    ) => {
        operations!(@stated $($command $runs $words, $does;)+ $($name $effect $arguments, $about;)+);

        $(#[async_trait(?Send)]
        impl Request for $arguments {
            $(const ANSWERS: Answers = $answers;)?

            async fn answer(self, run: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> { $answer(self, run, host, reply).await }
        })+

        pub fn each(visitor: &mut impl Visitor) {
            $(visitor.request::<$arguments>();)+
            $(visitor.command::<$words>();)+
        }
    };
    (@stated $($name:literal $effect:ident $arguments:ty, $about:literal;)+) => {
        $(impl Operation for $arguments {
            const NAME: &'static str = $name;
            const ABOUT: &'static str = $about;
            const EFFECT: Effect = Effect::$effect;
        })+
    };
}

operations! {
    commands {
        "connect" Run Connect, "Open a machine shell, a service client, or a command inside a deployed container";
        "exec" Run Exec, "Run a local command with the app's settings and service connections";
        "logs" Read Logs, "Read the standard output and errors of every container of an app, process or service";
    }
    requests {
        "up" Change Up => development::up, "Run the apps and their services locally, and follow edits", Answers::Held;
        "config" Read Config => development::config, "Print the evaluated definition as JSON", Answers::Stated(Document::schema);
        "generate" Change Generate => development::generate, "Write each app's typed interface and list the files";
        "prune" Replace Prune => development::prune, "Remove what ended sessions, expired containers, deleted checkouts and unused engines left";
        "rebind" Replace Rebind => development::rebind, "Give up a Docker engine that is gone, with its data, and bind the checkout to the one in use";
        "plan" Change Plan => releases::plan, "Show placement, observed resources and proposed changes without applying them";
        "apply" Replace Apply => releases::apply, "Apply the definition or a saved plan locally or on the environment's machines";
        "rollback" Change Rollback => releases::rollback, "Plan the return to an earlier release of the apps, or restore it";
        "repeat" Change Repeat => releases::repeat, "Show the last run of a task that failed or was lost, or run it again with the release of its app";
        "destroy" Change Destroy => releases::destroy, "Plan the removal of what an environment holds, or remove it";
        "daemon status" Read Daemon<{ DaemonAction::Status }> => daemons::operate, "Read the supervisor's state of an installed daemon";
        "daemon restart" Run Daemon<{ DaemonAction::Restart }> => daemons::operate, "Ask the supervisor to restart an installed daemon";
        "state inspect" Read Inspect => state::inspect, "Read stored release identities, claims, assignments and operation receipts";
        "state history" Read Revisions => state::history, "List retained deployment revisions with the newest first";
        "state repair" Change Repair => state::repair, "Settle interrupted operations from their recorded and native evidence";
        "state settle" Change Settle => state::settle, "Decide a request with a lost reply after looking at its supplier";
        "state adopt" Change Adopt => state::adopt, "Record the native identity of a declared existing machine";
        "state unlock" Replace Unlock => state::unlock, "Release the claim on an environment's state after the previous holder has stopped";
        "state move" Replace Move => state::transfer, "Move the state of every environment from the declared store to another one and close the old store";
        "state share" Replace Share => state::share, "Seal the state of every environment, and the plans saved after it, to the readers in a file";
        "reindex" Change Reindex => databases::reindex, "Rebuild the PostgreSQL indexes built before an update of their extension, beside reads and writes";
        "backup create" Create BackupCreate => backups::create, "Capture databases and key-value stores and keep them in the declared backup bucket until you remove them";
        "backup list" Read BackupList => backups::list, "List archives for the environment, including databases removed from the definition";
        "backup test" Create BackupTest => backups::test, "Restore an archive or a live database into a temporary server and check what it holds";
        "backup remove" Change BackupRemove => backups::remove, "Plan the removal of one archive by its ID, such as one nobody can read, or remove it";
        "backup restore" Change BackupRestore => backups::restore, "List what the supplier of a hosted database holds, plan its return to a backup or a time on a new server, or carry it out";
        "delivery" Replace Delivery => releases::deliver, "Deliver an exact GitHub revision and reconcile preview lifetimes", Answers::Each;
        "metrics" Create Metrics => telemetry::sample, "Sample hosts, containers, PostgreSQL, Redis and declared Prometheus endpoints";
        "cost" Read Cost => telemetry::cost, "Report provider catalog tariffs and optional account billing evidence";
        "telemetry query" ReadLocal Query => telemetry::query, "Read retained OpenTelemetry evidence or project a service or error report";
        "telemetry probe" Create Probe => telemetry::probe, "Probe an HTTP, TCP or TLS endpoint from this machine and retain the result";
        "telemetry slo" Change Evaluation => telemetry::evaluate, "Evaluate a service level objective against stored independent probes";
        "telemetry alert" Change Thresholds => telemetry::alert, "Judge the declared limits of an environment on its stored metrics, and end the alerts of a subject that is gone";
        "telemetry releases" Change ReleaseImport => telemetry::import, "Import recorded release operations from a named environment into observation history";
        "telemetry retention" Replace Retention => telemetry::retain, "Show or change how long the observation history keeps each signal and probe checks";
    }
}
