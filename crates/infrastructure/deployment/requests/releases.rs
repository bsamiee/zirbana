use core::fmt;
use core::num::NonZero;
use std::path::{Path, PathBuf};

use clap::ValueHint;
use futures::future::OptionFuture;
use schemars::JsonSchema;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use serde_with::base64::Base64;
use serde_with::serde_as;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Id, Kind, LOCAL};
use zirbana_state::Readers;

use super::{Answer, Reply, declared};
use crate::continuity::removal;
use crate::host::{Host, Run};
use crate::plan::{Executable, Target};
use crate::retirement::{Retirement, Selection};
use crate::rollout::Applied;
use crate::{DeploymentError, delivery, inspection, report, rollback};

// --- [TYPES] ---------------------------------------------------------------------------

#[expect(clippy::empty_structs_with_brackets, reason = "Tool arguments decode from a JSON object, which a unit struct refuses")]
#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
pub struct Generate {}

#[derive(Debug, Serialize)]
struct GeneratedFiles {
    files: Vec<PathBuf>,
}

impl fmt::Display for GeneratedFiles {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.files.iter().try_for_each(|path| writeln!(out, "{}", path.display())) }
}

#[derive(Debug, Default, Deserialize, JsonSchema, clap::Args)]
pub struct Selected {
    #[arg(value_name = "APP", help = "Change these apps alone, with what they need, such as `app:shop`. Defaults to every app")]
    #[serde(default)]
    pub apps: Vec<Id<{ Kind::App }>>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    #[arg(default_value = LOCAL, help = "The environment")]
    #[serde(default)]
    pub environment: Target,
    #[command(flatten)]
    #[serde(flatten)]
    pub selected: Selected,
    #[arg(long, value_name = "FILE", value_hint = ValueHint::FilePath, help = "Save the plan to this file for `apply`")]
    pub out: Option<PathBuf>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Apply {
    #[arg(help = "The environment. Defaults to local")]
    pub environment: Option<Target>,
    #[command(flatten)]
    #[serde(flatten)]
    pub selected: Selected,
    #[arg(long, value_name = "FILE", value_hint = ValueHint::FilePath, help = "Apply or resume the plan that `plan`, `rollback`, `destroy` or `backup remove` saved to this file")]
    pub plan: Option<PathBuf>,
    #[arg(long, help = "Maximum concurrent operations of a deployment. Defaults to the controller's available processors")]
    pub parallel: Option<NonZero<usize>>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Rollback {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(long, value_name = "UUID", help = "Restore this release, or this release of one app, instead of the one before the current")]
    pub to: Option<Uuid>,
    #[command(flatten)]
    #[serde(flatten)]
    pub review: Review,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Destroy {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(long, help = "Select all workloads instead of obsolete resources")]
    #[serde(default)]
    pub workloads: bool,
    #[arg(long, value_name = "RESOURCE", help = "Delete the data of an undeclared resource the plan keeps, named as it prints it")]
    #[serde(default)]
    pub delete: Vec<String>,
    #[command(flatten)]
    #[serde(flatten)]
    pub review: Review,
}

#[derive(Debug, Default, Deserialize, JsonSchema, clap::Args)]
pub struct Review {
    #[arg(long, help = "Apply the plan")]
    #[serde(skip)]
    pub apply: bool,
    #[arg(long, conflicts_with = "apply", value_name = "FILE", value_hint = ValueHint::FilePath, help = "Save the plan to this file for `apply`")]
    pub out: Option<PathBuf>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Delivery {
    #[command(subcommand)]
    pub action: Option<delivery::Action>,
    #[command(flatten)]
    #[serde(default)]
    pub settings: delivery::Settings,
}

#[serde_as]
#[derive(Serialize, Deserialize, derive_more::From)]
#[serde(rename_all = "lowercase")]
pub(super) enum Saved {
    Deployment(Box<Executable>),
    Rollback(rollback::Rollback),
    Removal(Retirement),
    Archive(removal::Removal),
    #[from(skip)]
    Sealed {
        environment: Name,
        #[serde_as(as = "Base64")]
        contents: Vec<u8>,
    },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn generate(_: Generate, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    declared(lifetime, host, None, async |run, document| reply.send(&GeneratedFiles { files: run.bounded(async || crate::configuration::write(&document.backend, &document.apps, host).await).await? }))
        .await
}

pub(super) async fn plan(Plan { environment, selected, out }: Plan, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    declared(lifetime, host, environment.name(), async |run, document| {
        let plan = crate::plan::inspect(run, document, &environment, &selected.apps.into_iter().collect(), host, out.is_some()).await?;
        let readers = sealing(environment.name().filter(|_| out.is_some()), run, document, host).await;
        reply.send_partial(plan, |plan| match (out, plan) {
            (_, plan) if plan.partial() => Some(DeploymentError::PartialPlan(Box::new(plan))),
            (None, _) => None,
            (Some(path), report::Plan { executable: Some(executable), .. }) => readers.and_then(|readers| Saved::Deployment(executable).write(host, &path, readers.as_ref())).err(),
            (Some(_), report::Plan { environment: target, .. }) =>
                Some(DeploymentError::Unsupported { target, reason: "local plans run from their own checkout. Save the plan of a named environment".into() }),
        })
    })
    .await
}

pub(super) async fn apply(Apply { environment, selected, plan, parallel }: Apply, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    match (environment, plan) {
        (environment, None) => {
            let environment = environment.unwrap_or_default();
            declared(lifetime, host, environment.name(), async |run, document| {
                deployed(Box::pin(crate::rollout::apply(&run.with_parallel(parallel), document, (&environment, &selected.apps.into_iter().collect()), host)).await, reply)
            })
            .await
        }
        (None, Some(path)) => {
            let bytes = lifetime.bounded(async || fs_err::tokio::read(host.root.join(path)).await.map_err(DeploymentError::from)).await?;
            let saved = zirbana::decoding::read::<Saved>(&bytes)?;
            declared(lifetime, host, None, async |run, document| Box::pin(saved.apply(run, document, host, parallel, reply)).await).await
        }
        (Some(_), Some(_)) => Err(DeploymentError::Destination { name: "plan".into(), reason: "the saved plan already names its environment".into() }),
    }
}

pub(super) async fn rollback(Rollback { environment, to, review }: Rollback, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| {
        let plan = rollback::plan(run, document, &environment, host, to).await?;
        let unresolved = plan.partial().then_some(DeploymentError::Unresolved("rollback observations"));
        Box::pin(review.complete(plan.into(), unresolved, run, document, host, reply)).await
    })
    .await
}

pub(super) async fn destroy(Destroy { environment, workloads, delete, review }: Destroy, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    let selection = match (workloads, delete) {
        (false, data) => Selection::Obsolete { data: data.into_iter().collect() },
        (true, data) if data.is_empty() => Selection::Workloads,
        (true, _) => return Err(DeploymentError::Destination { name: environment.to_string(), reason: "choose all workloads or name obsolete data to delete".to_owned() }),
    };
    declared(lifetime, host, Some(&environment), async |run, document| {
        let plan = run.bounded(async || crate::retirement::plan(run, document, &environment, host, selection).await).await?;
        let unresolved = plan.partial().then_some(DeploymentError::Unresolved("removal observations"));
        Box::pin(review.complete(plan.into(), unresolved, run, document, host, reply)).await
    })
    .await
}

pub(super) async fn deliver(Delivery { action, settings }: Delivery, run: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    let environment = settings.environment.clone();
    delivery::deliver(run, host, settings, action, reply).await.map_err(|error| error.within(environment))
}

impl Review {
    pub(super) async fn complete(self, plan: Saved, unresolved: Option<DeploymentError>, run: &Run, document: &Document, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        if self.apply {
            return plan.apply(run, document, host, None, reply).await;
        }
        let readers = sealing(self.out.as_ref().map(|_| plan.environment()), run, document, host).await;
        let sent = plan.shown().map_or(Ok(()), |plan| reply.send(plan));
        let written = self.out.map_or(Ok(()), |path| plan.write(host, &path, readers?.as_ref()));
        DeploymentError::all([sent, written].into_iter().filter_map(Result::err).chain(unresolved))
    }
}

impl Saved {
    fn write(&self, host: &Host, path: &Path, shared: Option<&Readers>) -> Result<(), DeploymentError> {
        let plain = serde_json::to_vec_pretty(self)?;
        let sealed = |readers: &Readers| Ok::<_, DeploymentError>(serde_json::to_vec_pretty(&Self::Sealed { environment: self.environment().clone(), contents: readers.seal(&plain)? })?);
        let written = shared.map(sealed).transpose()?;
        Ok(zirbana_filesystem::replace(&host.root.join(path), 0o600, written.as_deref().unwrap_or(&plain))?)
    }

    async fn apply(self, run: &Run, document: &Document, host: &Host, parallel: Option<NonZero<usize>>, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        let named = self.environment().clone();
        let applied = match self {
            Self::Sealed { environment, contents } => {
                let plain = inspection::unsealed(run, document, host, &environment, &contents).await?;
                Box::pin(zirbana::decoding::read::<Self>(plain.expose_secret())?.apply(run, document, host, parallel, reply)).await
            }
            Self::Removal(_) | Self::Archive(_) if parallel.is_some() =>
                Err(DeploymentError::Destination { name: "parallel".into(), reason: "a removal takes no limit of concurrent operations".into() }),
            Self::Deployment(plan) => deployed(Box::pin(plan.apply(&run.with_parallel(parallel), document, host)).await, reply),
            Self::Rollback(plan) => deployed(Box::pin(plan.restore(&run.with_parallel(parallel), document, host)).await, reply),
            Self::Removal(plan) => match plan.apply(run, document, host).await {
                Ok(applied) => reply.send_partial(applied, |applied| applied.partial().then_some(DeploymentError::Unresolved("removals"))),
                Err(error) => Err(error),
            },
            Self::Archive(plan) => plan.apply(run, document, host).await.and_then(|applied| reply.send(&applied)),
        };
        applied.map_err(|error| error.within(Some(named)))
    }

    fn shown(&self) -> Option<&dyn Answer> {
        match self {
            Self::Rollback(plan) => Some(plan),
            Self::Removal(plan) => Some(plan),
            Self::Archive(plan) => Some(plan),
            Self::Deployment(_) | Self::Sealed { .. } => None,
        }
    }

    const fn environment(&self) -> &Name {
        match self {
            Self::Deployment(plan) => &plan.environment,
            Self::Rollback(plan) => &plan.environment,
            Self::Removal(plan) => &plan.environment,
            Self::Archive(plan) => &plan.environment,
            Self::Sealed { environment, .. } => environment,
        }
    }
}

async fn sealing(environment: Option<&Name>, run: &Run, document: &Document, host: &Host) -> Result<Option<Readers>, DeploymentError> {
    OptionFuture::from(environment.map(|environment| inspection::readers(run, document, host, environment))).await.transpose().map(Option::flatten)
}

pub(crate) fn deployed(result: Result<Applied, DeploymentError>, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    match result {
        Err(DeploymentError::PartialPlan(plan)) => reply.send_partial(plan, |plan| [DeploymentError::PartialPlan(plan)]),
        result => reply.send_partial(result?, |applied| applied.outcome.failures),
    }
}
