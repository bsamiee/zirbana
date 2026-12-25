use core::fmt::Display;
use core::num::NonZero;
use core::str::FromStr;
use std::path::PathBuf;

use async_trait::async_trait;
use futures::future::LocalBoxFuture;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_with::DeserializeFromStr;
use tokio::io::AsyncWrite;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities::Duration;
use zirbana_monitoring::probes::ProbeIdentity;
use zirbana_terminal::process::{ExitStatus, Output};

use self::access::{Connect, Exec, Logs};
use self::backups::{BackupCreate, BackupList, BackupRemove, BackupTest};
use self::daemons::{Daemon, DaemonAction};
use self::releases::{Apply, Delivery, Destroy, Generate, Plan, Rollback};
use self::state::{Adopt, Inspect, Move, Repair, Revisions, Settle, Share, Unlock};
use self::telemetry::{Cost, Metrics, Objective, Probe, Query, ReleaseImport, Retention};
use crate::host::{Host, Run};
use crate::observation::history_path;
use crate::{Cancel, Definition, DeploymentError, Recovery};

// --- [MODULES] -------------------------------------------------------------------------

pub mod access;
pub mod backups;
pub mod daemons;
pub mod releases;
pub mod state;
pub mod telemetry;

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Request: clap::Args + DeserializeOwned + JsonSchema + 'static {
    const NAME: &'static str;
    const ABOUT: &'static str;
    const EFFECT: Effect;
    const REPEATS: bool = false;

    fn answer<'run>(self, run: &'run Run, host: &'run Host, reply: &'run mut dyn Reply) -> LocalBoxFuture<'run, Result<(), DeploymentError>>;
}

#[async_trait(?Send)]
pub trait Command: clap::Args + DeserializeOwned + JsonSchema + 'static {
    const NAME: &'static str;
    const ABOUT: &'static str;
    const EFFECT: Effect = Effect::Run;

    async fn attach(self, run: &Run, host: &Host) -> Result<ExitStatus, DeploymentError>;

    async fn capture(self, run: &Run, host: &Host, streams: Streams<'_>) -> Result<Output<Cancel>, DeploymentError>;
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

pub trait Visitor {
    fn request<R: Request>(&mut self);

    fn command<C: Command>(&mut self);
}

pub trait Answer: erased_serde::Serialize + Display {}

impl<T: Serialize + Display> Answer for T {}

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

#[derive(Debug, Clone, Copy, Default, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String", description = "An archive UUID, or latest for the newest retained archive of the database")]
pub enum ArchiveId {
    Exact(Uuid),
    #[default]
    Latest,
}

impl ArchiveId {
    pub(crate) const LATEST: &'static str = "latest";
}

impl FromStr for ArchiveId {
    type Err = uuid::Error;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            Self::LATEST => Ok(Self::Latest),
            _ => text.parse().map(Self::Exact),
        }
    }
}

#[derive(Debug, Clone, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String", description = "An HTTP request header as name:value")]
pub struct HeaderArgument(pub http::HeaderName, pub http::HeaderValue);

impl FromStr for HeaderArgument {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (name, value) = text.split_once(':').ok_or("expected a header name followed by a colon and value")?;
        Ok(Self(name.parse::<http::HeaderName>().map_err(|error| error.to_string())?, value.trim().parse::<http::HeaderValue>().map_err(|error| error.to_string())?))
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProbeArguments {
    #[arg(long)]
    pub name: String,
    #[arg(long)]
    pub location: String,
    #[arg(long)]
    pub namespace: String,
    #[arg(long)]
    pub environment: String,
    #[arg(long, default_value_t = ProbeArguments::cadence())]
    #[serde(default = "ProbeArguments::cadence")]
    pub every: Duration,
}

impl ProbeArguments {
    const fn cadence() -> Duration { Duration::from_secs(const { NonZero::new(60).unwrap() }) }

    #[must_use]
    pub fn identity(&self) -> ProbeIdentity<'_> { ProbeIdentity { namespace: &self.namespace, environment: &self.environment, name: &self.name, location: &self.location } }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
pub struct History {
    #[arg(long, help = "SQLite observation database. Defaults to `ZIRBANA_OBSERVATIONS`, then the engine's user store")]
    pub history: Option<PathBuf>,
}

impl History {
    #[must_use]
    pub fn path(self, host: &Host) -> PathBuf { history_path(host, self.history) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn defined<T>(run: &Run, host: &Host, work: impl AsyncFnOnce(&Run, &Definition) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let definition = Definition::load(run, host).await?;
    work(&run.within(definition.document().timeout), &definition).await.map_err(|error| definition.with_source(error))
}

async fn declared<T>(lifetime: &Run, host: &Host, environment: Option<&Name>, work: impl AsyncFnOnce(&Run, &Document) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let answered = defined(lifetime, host, async |run, definition| work(run, definition.document()).await).await;
    answered.map_err(|error| error.within(environment.cloned()))
}

impl Recovery {
    #[must_use]
    pub const fn request(self) -> &'static str {
        match self {
            Self::Unlock => Unlock::NAME,
            Self::Replan => Plan::NAME,
            Self::ResumeRetirement => Destroy::NAME,
            Self::VerifyBackup => BackupList::NAME,
            Self::InspectState => Inspect::NAME,
            Self::RepairState => Repair::NAME,
            Self::SettleRequest => Settle::NAME,
        }
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

macro_rules! requests {
    ($($name:literal $effect:ident $arguments:ty => $answer:path, $about:literal $(, repeats: $repeats:literal)?;)+) => {
        $(impl Request for $arguments {
            const NAME: &'static str = $name;
            const ABOUT: &'static str = $about;
            const EFFECT: Effect = Effect::$effect;
            $(const REPEATS: bool = $repeats;)?

            fn answer<'run>(self, run: &'run Run, host: &'run Host, reply: &'run mut dyn Reply) -> LocalBoxFuture<'run, Result<(), DeploymentError>> {
                Box::pin($answer(self, run, host, reply))
            }
        })+

        pub fn each(visitor: &mut impl Visitor) {
            visitor.command::<Connect>();
            visitor.command::<Exec>();
            visitor.command::<Logs>();
            $(visitor.request::<$arguments>();)+
        }
    };
}

requests! {
    "generate" Change Generate => releases::generate, "Write each app's typed interface and list the files";
    "plan" Read Plan => releases::plan, "Show placement, observed resources and proposed changes without applying them";
    "apply" Replace Apply => releases::apply, "Apply the definition or a saved plan locally or on the environment's machines";
    "rollback" Read Rollback => releases::rollback, "Plan or restore an earlier release of the apps";
    "destroy" Read Destroy => releases::destroy, "Plan or remove the resources an environment no longer declares";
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
    "backup create" Create BackupCreate => backups::create, "Capture PostgreSQL databases and publish them to the declared backup bucket";
    "backup list" Read BackupList => backups::list, "List archives for the environment, including databases removed from the definition";
    "backup test" Create BackupTest => backups::test, "Restore an archive or a live database into a temporary PostgreSQL instance and compare its inventory";
    "backup remove" Read BackupRemove => backups::remove, "Plan or delete one archive by its ID, such as one nobody can read";
    "delivery" Replace Delivery => releases::deliver, "Deliver an exact GitHub revision and reconcile preview lifetimes", repeats: true;
    "metrics" Change Metrics => telemetry::sample, "Sample hosts, containers, PostgreSQL, Redis and declared Prometheus endpoints";
    "cost" Read Cost => telemetry::cost, "Report provider catalog tariffs and optional account billing evidence";
    "telemetry query" ReadLocal Query => telemetry::query, "Read retained OpenTelemetry evidence or project a service or error report";
    "telemetry probe" Change Probe => telemetry::probe, "Probe an HTTP, TCP or TLS endpoint from this machine and retain the result";
    "telemetry slo" Change Objective => telemetry::evaluate, "Evaluate a service level objective against stored independent probes";
    "telemetry releases" Change ReleaseImport => telemetry::import, "Import recorded release operations from a named environment into observation history";
    "telemetry retention" Replace Retention => telemetry::retain, "Show or change how long the observation history keeps each signal and probe checks";
}
