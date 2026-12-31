use core::fmt::Display;
use core::marker::PhantomData;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use schemars::JsonSchema;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::base64::Base64;
use serde_with::serde_as;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_object_storage::RestoreConditions;
use zirbana_state::{KeyFault, StateFailure};

use super::Applied;
use super::redeployment::{Redeployment, VersionPlan};
use crate::application::task::Repetition;
use crate::continuity::recovery::{self, Forgotten, FormerContents, Restore, Withdrawal};
use crate::continuity::removal::{self, Removal};
use crate::definition::disclosure::Printable;
use crate::errors::unsupported_by;
use crate::host::Host;
use crate::operator::{Context, Operator};
use crate::plan::report::{PartialPlan, Plan};
use crate::plan::{Executable, Proposal};
use crate::retirement::{self, Retirement};
use crate::state::Snapshot;
use crate::state::plans::saving_scope;
use crate::state::work::Disclosed;
use crate::state::work::continuity::DataChange;
use crate::{DeploymentError, RunHandle};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORTS]

#[derive(Debug, Serialize, JsonSchema, derive_more::Display, derive_more::From)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum ApplyReport {
    #[from]
    Receipt(RunHandle),
    #[from(Applied)]
    Applied(Box<Applied>),
    #[from]
    PartialPlan(Box<Plan>),
    #[from]
    Removed(retirement::Applied),
    #[from]
    ArchiveRemoved(removal::Removed),
    #[from(recovery::Restored)]
    Restored(Box<recovery::Restored>),
    #[from]
    FormerDataRemoved(Forgotten),
}

impl ApplyReport {
    pub(crate) fn answered(result: Result<impl Into<Self>, DeploymentError>) -> Result<Self, DeploymentError> {
        let report = match result.map_err(DeploymentError::into_source::<PartialPlan>) {
            Ok(report) => report.into(),
            Err(Ok(PartialPlan(plan))) => Self::PartialPlan(plan),
            Err(Err(failure)) => return Err(failure),
        };
        match report {
            Self::Applied(applied) if applied.outcome.errors().any(DeploymentError::needs_group) => Err(DeploymentError::all(applied.outcome.into_errors()).err().unwrap_or(DeploymentError::Regroup)),
            report => Ok(report),
        }
    }

    pub(crate) fn applied(&self) -> Option<&Applied> {
        match self {
            Self::Applied(applied) => Some(applied),
            Self::Restored(restored) => restored.applied.as_ref(),
            Self::Receipt(_) | Self::PartialPlan(_) | Self::Removed(_) | Self::ArchiveRemoved(_) | Self::FormerDataRemoved(_) => None,
        }
    }

    pub(crate) fn into_failures(self) -> Vec<DeploymentError> {
        match self {
            Self::Applied(applied) => applied.outcome.into_errors().collect(),
            Self::PartialPlan(plan) => vec![PartialPlan(plan).into()],
            Self::Removed(removed) => removed.unresolved(),
            Self::Restored(restored) => restored.into_failures(),
            Self::Receipt(_) | Self::ArchiveRemoved(_) | Self::FormerDataRemoved(_) => Vec::new(),
        }
    }
}

#[derive(derive_more::Debug, Serialize, JsonSchema, derive_more::Display)]
#[serde(transparent)]
#[schemars(with = "Report", bound = "Report: JsonSchema")]
#[display("{text}")]
pub struct Rendered<Report> {
    pub(crate) output: Value,
    #[serde(skip)]
    pub(crate) text: String,
    #[serde(skip)]
    report: PhantomData<fn() -> Report>,
}

impl<Report: Serialize + Display + Printable> Rendered<Report> {
    pub(crate) const fn recorded(output: Value, text: String) -> Self { Self { output, text, report: PhantomData } }

    pub(crate) fn new(report: &Report) -> Result<Self, DeploymentError> { Ok(Self::recorded(serde_json::to_value(report)?, report.to_string())) }
}

#[derive(Debug, Serialize, JsonSchema, derive_more::Display)]
#[serde(untagged)]
#[schemars(with = "Plan")]
pub enum Reviewed<Plan> {
    Plan(Rendered<Plan>),
    Recorded(Rendered<ApplyReport>),
}

// --- [PLANS]

pub(crate) trait Reviewable {
    type Report: Serialize + JsonSchema + Display + Printable;

    const KEEPS_IMAGES: bool = false;

    fn rendered(&self) -> Result<Rendered<Self::Report>, DeploymentError>;

    fn into_saved(self) -> (Option<DeploymentError>, Result<Saved, DeploymentError>);
}

impl Reviewable for Proposal<'_> {
    type Report = Plan;

    const KEEPS_IMAGES: bool = true;

    fn rendered(&self) -> Result<Rendered<Plan>, DeploymentError> { Rendered::new(&self.plan) }

    fn into_saved(self) -> (Option<DeploymentError>, Result<Saved, DeploymentError>) {
        let Self { plan, executable, .. } = self;
        let executable = executable.ok_or_else(|| unadmitted(&plan.environment));
        (plan.resolved().err(), executable.map(Saved::Deployment))
    }
}

impl Reviewable for Redeployment {
    type Report = VersionPlan;

    const KEEPS_IMAGES: bool = true;

    fn rendered(&self) -> Result<Rendered<VersionPlan>, DeploymentError> { Rendered::new(&self.plan) }

    fn into_saved(self) -> (Option<DeploymentError>, Result<Saved, DeploymentError>) {
        let (is_partial, open) = (self.plan.is_partial(), || DeploymentError::Unresolved("observations of the environment"));
        (is_partial.then(open), (!is_partial).then(|| self.into()).ok_or_else(open))
    }
}

impl Reviewable for Retirement {
    type Report = Retirement<Disclosed>;

    fn rendered(&self) -> Result<Rendered<Retirement<Disclosed>>, DeploymentError> { Rendered::new(&self.disclosed()) }

    fn into_saved(self) -> (Option<DeploymentError>, Result<Saved, DeploymentError>) { (self.is_partial().then_some(DeploymentError::Unresolved("removal observations")), Ok(self.into())) }
}

impl Reviewable for Repetition {
    type Report = Self;

    fn rendered(&self) -> Result<Rendered<Self>, DeploymentError> { Rendered::new(self) }

    fn into_saved(self) -> (Option<DeploymentError>, Result<Saved, DeploymentError>) { (None, Ok(self.without_output().into())) }
}

impl Reviewable for Removal {
    type Report = Self;

    fn rendered(&self) -> Result<Rendered<Self>, DeploymentError> { Rendered::new(self) }

    fn into_saved(self) -> (Option<DeploymentError>, Result<Saved, DeploymentError>) { (None, Ok(self.into())) }
}

impl Reviewable for FormerContents {
    type Report = Self;

    fn rendered(&self) -> Result<Rendered<Self>, DeploymentError> { Rendered::new(self) }

    fn into_saved(self) -> (Option<DeploymentError>, Result<Saved, DeploymentError>) { (None, Ok(self.into())) }
}

macro_rules! saved_plans {
    ($($kind:ident($plan:ident: $type:ty) of $environment:expr;)+) => {
        #[derive(Serialize, Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub(crate) enum Saved { $($kind(Box<$type>)),+ }

        $(impl From<$type> for Saved {
            fn from(plan: $type) -> Self { Self::$kind(Box::new(plan)) }
        })+

        impl Saved {
            pub(crate) const fn environment(&self) -> &Name { match self { $(Self::$kind($plan) => $environment),+ } }

            pub(crate) async fn apply(self, operator: &Operator<'_>) -> Result<ApplyReport, DeploymentError> {
                match self { $(Self::$kind(plan) => ApplyReport::answered(Box::pin(plan.apply(operator)).await)),+ }
            }
        }
    };
}

saved_plans! {
    Deployment(executable: Executable) of &executable.environment;
    Redeployment(redeployment: Redeployment) of &redeployment.plan.environment;
    Repetition(last: Repetition) of &last.environment;
    Removal(retirement: Retirement) of &retirement.environment;
    Archive(removal: Removal) of &removal.environment;
    Restore(restore: Restore) of restore.environment();
    Withdrawal(withdrawal: Withdrawal) of &withdrawal.environment;
    FormerData(former: FormerContents) of &former.environment;
}

impl Saved {
    pub(crate) fn bucket_restores(&self) -> impl Iterator<Item = (&Address, &RestoreConditions)> {
        let entries = if let Self::Restore(restore) = self
            && let Restore::Data(restoration) = &**restore
        {
            restoration.entries.as_slice()
        } else {
            &[]
        };
        entries.iter().filter_map(|entry| if let DataChange::Bucket { restore } = &entry.change { Some((entry.data.owner()?, restore.conditions())) } else { None })
    }

    pub(crate) fn release(&self) -> Option<Uuid> { if let Self::Deployment(executable) = self { Some(executable.revision.id) } else { None } }

    async fn record(&self, operator: &Operator<'_>) -> Result<(), DeploymentError> {
        let (executable, releases) = match self {
            Self::Deployment(executable) => (executable, BTreeSet::new()),
            Self::Redeployment(redeployment) => (redeployment.executable.as_ref().ok_or_else(|| unadmitted(self.environment()))?, redeployment.plan.returning().collect()),
            Self::Repetition(_) | Self::Removal(_) | Self::Archive(_) | Self::Restore(_) | Self::Withdrawal(_) | Self::FormerData(_) => return Ok(()),
        };
        Box::pin(executable.record(operator, releases)).await
    }
}

// --- [FILES]

#[serde_as]
#[derive(Serialize, Deserialize, strum::EnumDiscriminants)]
#[serde(rename_all = "lowercase")]
#[strum_discriminants(name(FileKind), derive(PartialOrd, Ord, Deserialize), serde(rename_all = "lowercase"))]
pub(crate) enum SavedFile {
    Plan(Saved),
    Sealed {
        environment: Name,
        #[serde_as(as = "Base64")]
        contents: Vec<u8>,
    },
}

impl SavedFile {
    pub(crate) async fn require_vacant(host: &Host, path: &Path) -> Result<(), DeploymentError> {
        let present = zirbana_filesystem::existing(fs_err::tokio::read(host.root.join(path)).await)?.unwrap_or_default();
        let is_free = present.is_empty() || zirbana::decoding::read::<BTreeMap<FileKind, Value>>(&present).is_ok_and(|kinds| kinds.len() == 1);
        is_free.ok_or_else(|| DeploymentError::Destination { name: path.display().to_string(), reason: "it holds something other than a saved plan. Name another file".to_owned() })
    }

    pub(crate) async fn write(plan: Saved, operator: &Operator<'_>, path: &Path) -> Result<(), DeploymentError> {
        plan.record(operator).await?;
        let readers = operator.run.bounded(async || Ok::<_, DeploymentError>(operator.partition().await?.readers().await?)).await?;
        let file = match readers {
            Some(readers) => Self::Sealed { environment: operator.name().clone(), contents: readers.seal(&serde_json::to_vec(&plan)?)? },
            None => Self::Plan(plan),
        };
        let (path, bytes) = (operator.host.root.join(path), serde_json::to_vec_pretty(&file)?);
        let replacing = tokio::task::spawn_blocking(move || zirbana_filesystem::replace(&path, Some(0o600), bytes.as_slice()));
        Ok(replacing.await.map_err(io::Error::from)??)
    }

    pub(crate) const fn environment(&self) -> &Name {
        match self {
            Self::Plan(plan) => plan.environment(),
            Self::Sealed { environment, .. } => environment,
        }
    }

    pub(crate) async fn open(self, context: &Context<'_>) -> Result<Saved, DeploymentError> {
        match self {
            Self::Plan(plan) => Ok(plan),
            Self::Sealed { environment, contents } => {
                let partition = context.partition().await?;
                let key = partition.key.as_deref().ok_or(StateFailure::Key(KeyFault::Missing))?;
                let plan = zirbana::decoding::read::<Saved>(key.open(&contents)?.expose_secret())?;
                let refused = || DeploymentError::Destination { name: environment.to_string(), reason: "the plan names a different environment than its saved envelope".to_owned() };
                (plan.environment() == &environment).ok_or_else(refused)?;
                Ok(plan)
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(crate) async fn keeping_images<T>(&self, saving: impl AsyncFnOnce() -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let holder = self.host.claimant(format_args!("save a plan for {}", self.name()));
        let claiming = self.run.bounded(async || Ok::<_, DeploymentError>(self.partition().await?.claim_until::<Address, Snapshot>(saving_scope(), &holder, self.run.interrupted()).await?));
        let claim = claiming.await?;
        claim.during(async |_| saving().await).await
    }
}

fn unadmitted(environment: &Name) -> DeploymentError {
    unsupported_by(environment, "its network has yet to admit this computer, and the machines behind it are read only then. Apply without a saved plan")
}
