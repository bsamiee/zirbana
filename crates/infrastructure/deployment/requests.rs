use core::fmt::Display;
use core::num::NonZero;
use core::str::FromStr;

use async_trait::async_trait;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_with::DeserializeFromStr;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::quantities::Duration;
use zirbana_monitoring::probes::ProbeIdentity;

use crate::host::{Host, Run};
use crate::{Definition, DeploymentError};

// --- [MODULES] -------------------------------------------------------------------------

mod access;
mod backups;
mod daemons;
mod failures;
mod releases;
mod state;
mod telemetry;

pub use access::{Connect, Exec, Logs};
pub use backups::{BackupCreate, BackupList, BackupTest};
pub use daemons::{Daemon, DaemonAction, DaemonError, DaemonInstance, DaemonReport};
pub use failures::FailureClass;
pub(crate) use releases::deployed;
pub use releases::{Apply, Delivery, Destroy, Generate, Plan, Review, Rollback, Selected};
pub use state::{Adopt, Inspect, Move, Repair, Revisions, Settle, Share, StateLocation, Unlock};
pub use telemetry::{BillingPeriod, Cost, Metrics, Objective, Probe, Query, ReleaseImport, Retention};

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait(?Send)]
pub trait Request: clap::Args + DeserializeOwned + JsonSchema + 'static {
    const NAME: &'static str;
    const ABOUT: &'static str;
    const EFFECT: Effect;
    const REPEATS: bool = false;

    fn environment(&self) -> Option<&Name> { None }

    async fn answer(self, run: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError>;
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
    fn visit<R: Request>(&mut self);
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn each(visitor: &mut impl Visitor) {
    visitor.visit::<Generate>();
    visitor.visit::<Plan>();
    visitor.visit::<Apply>();
    visitor.visit::<Rollback>();
    visitor.visit::<Destroy>();
    visitor.visit::<Daemon<{ DaemonAction::Status }>>();
    visitor.visit::<Daemon<{ DaemonAction::Restart }>>();
    visitor.visit::<Inspect>();
    visitor.visit::<Revisions>();
    visitor.visit::<Repair>();
    visitor.visit::<Settle>();
    visitor.visit::<Adopt>();
    visitor.visit::<Unlock>();
    visitor.visit::<Move>();
    visitor.visit::<Share>();
    visitor.visit::<BackupCreate>();
    visitor.visit::<BackupList>();
    visitor.visit::<BackupTest>();
    visitor.visit::<Delivery>();
    visitor.visit::<Metrics>();
    visitor.visit::<Query>();
    visitor.visit::<Probe>();
    visitor.visit::<Objective>();
    visitor.visit::<ReleaseImport>();
    visitor.visit::<Retention>();
    visitor.visit::<Cost>();
}

pub async fn answer(request: impl Request, run: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    let environment = request.environment().cloned();
    request.answer(run, host, reply).await.map_err(|error| error.within(environment))
}

pub async fn defined<T>(run: &Run, host: &Host, work: impl AsyncFnOnce(&Run, &Definition) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let definition = Definition::load(run, host).await?;
    work(&run.within(definition.document().timeout), &definition).await.map_err(|error| definition.with_source(error))
}
