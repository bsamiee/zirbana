use core::fmt::Display;
use core::marker::PhantomData;
use std::io;
use std::path::Path;
use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, EnvironmentAddress, Segment};
use zirbana_object_storage::RestoreConditions;
use zirbana_state::{Scope, Sealed};

use super::Applied;
use crate::application::task::Repetition;
use crate::continuity::recovery::hosted::{self, Restorable};
use crate::continuity::recovery::{self, Forgotten, FormerContents, RestorePlan, Withdrawal};
use crate::continuity::removal::{self, Removal};
use crate::definition::disclosure::Printable;
use crate::host::Host;
use crate::operator::{Context, Operator};
use crate::plan::report::{PartialPlan, Plan};
use crate::plan::{Executable, Planned, Proposal, ReleaseRequest};
use crate::retirement::{self, Retirement};
use crate::state::Snapshot;
use crate::state::work::continuity::{DataChange, Restoration};
use crate::{DeploymentError, Regroup, RunHandle};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) trait Reviewable {
    type Report: Serialize + JsonSchema + Display + Printable;

    fn rendered(&self) -> Result<Rendered<Self::Report>, DeploymentError>;
    fn into_payload(self) -> (Option<DeploymentError>, Result<Payload, DeploymentError>);
}

// --- [REPORTS]

#[derive(Debug, Serialize, JsonSchema, derive_more::Display, derive_more::From)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum ApplyReport {
    #[from]
    Receipt(RunHandle),
    #[from(Applied)]
    Applied(Box<Applied>),
    #[from]
    PartialPlan(Arc<Plan>),
    #[from]
    Removed(retirement::Applied),
    #[from(removal::Removed)]
    ArchiveRemoved(Box<removal::Removed>),
    #[from(recovery::data::Restored)]
    Restored(Box<recovery::data::Restored>),
    #[from(hosted::Restored)]
    HostedRestored(Box<hosted::Restored>),
    #[from]
    HostedWithdrawn(hosted::Withdrawn),
    #[from]
    FormerDataRemoved(Forgotten),
}

impl ApplyReport {
    pub(crate) fn answered(result: Result<impl Into<Self>, DeploymentError>) -> Result<Self, DeploymentError> {
        let report = match result {
            Ok(report) => report.into(),
            Err(failure) => Self::PartialPlan(failure.only().map(|PartialPlan(plan)| Arc::clone(plan)).ok_or(failure)?),
        };
        match report {
            Self::Applied(applied) if applied.outcome.errors().any(DeploymentError::needs_group) => Err(DeploymentError::all(applied.outcome.into_errors()).err().unwrap_or_else(|| Regroup.into())),
            report => Ok(report),
        }
    }

    pub(crate) fn applied(&self) -> Option<&Applied> {
        match self {
            Self::Applied(applied) => Some(applied),
            Self::Restored(restored) => restored.applied.as_ref(),
            Self::HostedRestored(restored) => restored.applied.as_ref(),
            Self::Receipt(_) | Self::PartialPlan(_) | Self::Removed(_) | Self::ArchiveRemoved(_) | Self::HostedWithdrawn(_) | Self::FormerDataRemoved(_) => None,
        }
    }

    pub(crate) fn into_failures(self) -> Vec<DeploymentError> {
        match self {
            Self::Applied(applied) => applied.outcome.into_errors().collect(),
            Self::PartialPlan(plan) => vec![PartialPlan(plan).into()],
            Self::Removed(removed) => removed.into_parts().1,
            Self::Restored(restored) => restored.into_failures(),
            Self::HostedRestored(restored) => restored.applied.into_iter().flat_map(|applied| applied.outcome.into_errors()).collect(),
            Self::Receipt(_) | Self::ArchiveRemoved(_) | Self::HostedWithdrawn(_) | Self::FormerDataRemoved(_) => Vec::new(),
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

impl<Report> Rendered<Report> {
    pub(crate) const fn recorded(output: Value, text: String) -> Self { Self { output, text, report: PhantomData } }

    pub(crate) fn new(report: &Report) -> Result<Self, DeploymentError>
    where Report: Serialize + Display + Printable {
        Ok(Self::recorded(serde_json::to_value(report)?, report.to_string()))
    }
}

#[derive(Debug, Serialize, JsonSchema, derive_more::Display)]
#[serde(untagged)]
#[schemars(with = "Plan")]
pub enum Reviewed<Plan> {
    Plan(Rendered<Plan>),
    Recorded(Rendered<ApplyReport>),
}

// --- [PLANS]

#[derive(Serialize, Deserialize)]
pub(crate) enum Payload {
    Deploy(Box<ReleaseRequest>),
    Saved(Saved),
}

macro_rules! saved_plans {
    ($($kind:ident($type:ty);)+) => {
        #[derive(Debug, Serialize, Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub(crate) enum Saved { $($kind(Box<$type>)),+ }

        $(impl From<$type> for Payload {
            fn from(plan: $type) -> Self { Self::Saved(Saved::$kind(Box::new(plan))) }
        })+

        impl Saved {
            pub(crate) async fn apply(self, operator: &Operator<'_>) -> Result<ApplyReport, DeploymentError> {
                match self { $(Self::$kind(plan) => ApplyReport::answered(Box::pin(plan.apply(operator)).await)),+ }
            }
        }
    };
}

saved_plans! {
    Deployment(Executable);
    Repetition(Repetition);
    Removal(Retirement);
    Archive(Removal);
    Restore(Restoration);
    HostedRestore(hosted::Restoration);
    Withdrawal(Withdrawal);
    HostedWithdrawal(hosted::Withdrawal);
    FormerData(FormerContents);
}

impl Saved {
    pub(crate) fn bucket_restores(&self) -> impl Iterator<Item = (&Address, &RestoreConditions)> {
        let entries = if let Self::Restore(restoration) = self { restoration.entries.as_slice() } else { &[] };
        entries.iter().filter_map(|entry| if let DataChange::Bucket { restore } = &entry.change { Some((entry.data.owner()?, restore.conditions())) } else { None })
    }

    pub(crate) fn release(&self) -> Option<Uuid> { if let Self::Deployment(executable) = self { Some(executable.revision.id) } else { None } }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SavedFile {
    pub(crate) environment: Name,
    plan: Sealed<(EnvironmentAddress, Saved)>,
}

impl SavedFile {
    pub(crate) async fn require_vacant(host: &Host, path: &Path) -> Result<(), DeploymentError> {
        let present = zirbana_filesystem::existing(fs_err::tokio::read(host.root.join(path)).await)?.unwrap_or_default();
        let is_free = present.is_empty() || zirbana::decoding::read::<Self>(&present).is_ok();
        is_free.ok_or_else(|| DeploymentError::refused(path.display(), "it holds something other than a saved plan. Name another file"))
    }

    pub(crate) async fn write(payload: Payload, operator: &Operator<'_>, path: &Path) -> Result<(), DeploymentError> {
        let Payload::Saved(plan) = payload else { return Err(unadmitted(operator.name())) };
        if let Saved::Deployment(executable) = &plan {
            Box::pin(executable.record(operator)).await?;
        }
        let readers = operator.run.bounded(async || Ok::<_, DeploymentError>(operator.partition().await?.readers().await?)).await?;
        let file = Self { environment: operator.name().clone(), plan: Sealed::new(&(operator.own_address(), plan), readers)? };
        let (path, bytes) = (operator.host.root.join(path), serde_json::to_vec_pretty(&file)?);
        let replacing = tokio::task::spawn_blocking(move || zirbana_filesystem::replace(&path, Some(0o600), bytes.as_slice()));
        Ok(replacing.await.map_err(io::Error::from)??)
    }

    pub(crate) async fn open(self, context: &Context<'_>) -> Result<Saved, DeploymentError> {
        let ((planned, plan), own) = (self.plan.open(context.partition().await?.key.as_deref())?, context.own_address());
        (planned == own).then_some(plan).ok_or_else(|| DeploymentError::refused(&self.environment, format_args!("the plan is for {planned}, and not for {own}")))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Reviewable for Proposal<'_> {
    type Report = Plan;

    fn rendered(&self) -> Result<Rendered<Plan>, DeploymentError> { Rendered::new(&self.plan) }

    fn into_payload(self) -> (Option<DeploymentError>, Result<Payload, DeploymentError>) {
        let Self { plan, executable, state } = self;
        let partial = plan.resolved().err();
        let payload = match (executable, state) {
            _ if partial.is_some() => Err(DeploymentError::unresolved("observations of the environment")),
            (Some(executable), _) => Ok(Payload::Saved(Saved::Deployment(executable))),
            (None, Planned::Opening(opening)) => Ok(Payload::Deploy(Box::new(opening.planner.intended.request.clone()))),
            (None, Planned::Ready(_) | Planned::Blocked) => Err(DeploymentError::unresolved("observations of the environment")),
        };
        (partial, payload)
    }
}

macro_rules! reviewed {
    ($($type:ty: |$plan:ident| $payload:expr $(, unresolved $open:expr)?;)+) => {
        $(impl Reviewable for $type {
            type Report = Self;

            fn rendered(&self) -> Result<Rendered<Self>, DeploymentError> { Rendered::new(self) }

            fn into_payload(self) -> (Option<DeploymentError>, Result<Payload, DeploymentError>) {
                let $plan = self;
                (None $(.or($open))?, $payload)
            }
        })+
    };
}

reviewed! {
    FormerContents: |former| Ok(former.into());
    Removal: |removal| Ok(removal.into());
    Repetition: |last| Ok(last.without_output().into());
    RestorePlan: |plan| match plan {
        Self::Data(restoration) => Ok((*restoration).into()),
        Self::Hosted(restoration) => Ok((*restoration).into()),
        Self::Withdrawal(withdrawal) => Ok(withdrawal.into()),
        Self::HostedWithdrawal(withdrawal) => Ok(withdrawal.into()),
        Self::HostedBackups(Restorable { instance, .. }) => Err(DeploymentError::refused(&instance, "state a supplier backup ID or a time with --at")),
    };
    Retirement: |retirement| Ok(retirement.into()), unresolved retirement.is_partial().then_some(DeploymentError::unresolved("removal observations"));
}

impl Operator<'_> {
    pub(crate) async fn keeping_images<T>(&self, saving: impl AsyncFnOnce() -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let holder = self.run.claimant(format_args!("save a plan for {}", self.name()));
        let scope = Scope::default().reading([Address::from(Segment::Artifacts).operation()]);
        let claiming = self.run.bounded(async || Ok::<_, DeploymentError>(self.partition().await?.claim_until::<Address, Snapshot>(scope, &holder, self.run.interrupted()).await?));
        let claim = claiming.await?;
        claim.during(async |_| saving().await).await
    }
}

pub(super) fn unadmitted(environment: &Name) -> DeploymentError {
    DeploymentError::refused(environment, "its network has yet to admit this computer, and the machines behind it are read only then. Apply without a saved plan")
}
