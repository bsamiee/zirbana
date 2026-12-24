use core::fmt;
use core::num::NonZero;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use clap::ValueHint;
use futures::future::OptionFuture;
use itertools::Either;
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

use super::{Answer, Effect, Reply, Request, defined};
use crate::host::{Host, Run};
use crate::plan::{Executable, Target};
use crate::retirement::{Retirement, Selection};
use crate::rollout::{Applied, ApplyReport};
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

#[async_trait(?Send)]
impl Request for Generate {
    const NAME: &'static str = "generate";
    const ABOUT: &'static str = "Write each app's typed interface and list the files";
    const EFFECT: Effect = Effect::Change;

    async fn answer(self, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        defined(lifetime, host, async |run, definition| {
            let document = definition.document();
            let files = run.bounded(async || crate::configuration::write(&document.backend, &document.apps, host).await).await?;
            reply.send(&GeneratedFiles { files })
        })
        .await
    }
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

#[async_trait(?Send)]
impl Request for Plan {
    const NAME: &'static str = "plan";
    const ABOUT: &'static str = "Show placement, observed resources and proposed changes without applying them";
    const EFFECT: Effect = Effect::Read;

    fn environment(&self) -> Option<&Name> { self.environment.name() }

    async fn answer(self, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        defined(lifetime, host, async |run, definition| {
            let apps = self.selected.apps.iter().cloned().collect();
            let plan = crate::plan::inspect(run, definition.document(), (&self.environment, &apps), host, self.out.is_some()).await?;
            let readers = sealing(self.out.as_deref().zip(self.environment.name()), run, definition.document(), host).await;
            reply.send_partial(plan, |plan| match (self.out, plan) {
                (_, plan) if plan.partial() => Some(DeploymentError::PartialPlan(Box::new(plan))),
                (None, _) => None,
                (Some(path), report::Plan { executable: Some(executable), .. }) => readers.and_then(|readers| Saved::Deployment(executable).write(host, &path, readers.as_ref())).err(),
                (Some(_), report::Plan { environment, .. }) =>
                    Some(DeploymentError::Unsupported { target: environment, reason: "local plans run from their own checkout. Save the plan of a named environment".into() }),
            })
        })
        .await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Apply {
    #[arg(help = "The environment. Defaults to local")]
    pub environment: Option<Target>,
    #[command(flatten)]
    #[serde(flatten)]
    pub selected: Selected,
    #[arg(long, value_name = "FILE", value_hint = ValueHint::FilePath, help = "Apply or resume the plan that `plan`, `rollback` or `destroy` saved to this file")]
    pub plan: Option<PathBuf>,
    #[arg(long, help = "Maximum concurrent operations of a deployment. Defaults to the controller's available processors")]
    pub parallel: Option<NonZero<usize>>,
}

#[async_trait(?Send)]
impl Request for Apply {
    const NAME: &'static str = "apply";
    const ABOUT: &'static str = "Apply the definition or a saved plan locally or on the environment's machines";
    const EFFECT: Effect = Effect::Replace;

    fn environment(&self) -> Option<&Name> { self.environment.as_ref()?.name() }

    async fn answer(self, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        let requested = match (self.environment, self.plan) {
            (environment, None) => Either::Left(environment.unwrap_or_default()),
            (None, Some(path)) => Either::Right(Saved::read(lifetime, host, &path).await?),
            (Some(_), Some(_)) => return Err(DeploymentError::Destination { name: "plan".into(), reason: "the saved plan already names its environment".into() }),
        };
        defined(lifetime, host, async |run, definition| {
            let document = definition.document();
            match requested {
                Either::Left(environment) => {
                    let apps = self.selected.apps.into_iter().collect();
                    deployed(Box::pin(crate::rollout::apply(&run.with_parallel(self.parallel), document, (&environment, &apps), host)).await, reply)
                }
                Either::Right(saved) => Box::pin(saved.apply(run, document, host, self.parallel, reply)).await,
            }
        })
        .await
    }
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

#[async_trait(?Send)]
impl Request for Rollback {
    const NAME: &'static str = "rollback";
    const ABOUT: &'static str = "Plan or restore an earlier release of the apps";
    const EFFECT: Effect = Effect::Read;

    fn environment(&self) -> Option<&Name> { Some(&self.environment) }

    async fn answer(self, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        defined(lifetime, host, async |run, definition| {
            let document = definition.document();
            let plan = rollback::plan(run, document, &self.environment, host, self.to).await?;
            let unresolved = plan.partial().then_some(DeploymentError::Unresolved("rollback observations"));
            Box::pin(self.review.complete(plan, unresolved, run, document, (host, &self.environment), reply)).await
        })
        .await
    }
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

#[async_trait(?Send)]
impl Request for Destroy {
    const NAME: &'static str = "destroy";
    const ABOUT: &'static str = "Plan or remove the resources an environment no longer declares";
    const EFFECT: Effect = Effect::Read;

    fn environment(&self) -> Option<&Name> { Some(&self.environment) }

    async fn answer(self, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        let selection = match (self.workloads, self.delete) {
            (false, data) => Selection::Obsolete { data: data.into_iter().collect() },
            (true, data) if data.is_empty() => Selection::Workloads,
            (true, _) => return Err(DeploymentError::Destination { name: self.environment.to_string(), reason: "choose all workloads or name obsolete data to delete".to_owned() }),
        };
        defined(lifetime, host, async |run, definition| {
            let document = definition.document();
            let plan = run.bounded(async || crate::retirement::plan(run, document, &self.environment, host, selection).await).await?;
            let unresolved = plan.partial().then_some(DeploymentError::Unresolved("removal observations"));
            Box::pin(self.review.complete(plan, unresolved, run, document, (host, &self.environment), reply)).await
        })
        .await
    }
}

#[derive(Debug, Default, Deserialize, JsonSchema, clap::Args)]
pub struct Review {
    #[arg(long, help = "Apply the plan")]
    #[serde(skip)]
    pub apply: bool,
    #[arg(long, conflicts_with = "apply", value_name = "FILE", value_hint = ValueHint::FilePath, help = "Save the plan to this file for `apply`")]
    pub out: Option<PathBuf>,
}

impl Review {
    async fn complete(
        self,
        plan: impl Answer + Into<Saved>,
        unresolved: Option<DeploymentError>,
        run: &Run,
        document: &Document,
        (host, environment): (&Host, &Name),
        reply: &mut dyn Reply,
    ) -> Result<(), DeploymentError> {
        if self.apply {
            plan.into().apply(run, document, host, None, reply).await
        } else {
            let readers = sealing(self.out.as_deref().map(|path| (path, environment)), run, document, host).await;
            let write = |saved: Saved, path: &Path| readers.and_then(|readers| saved.write(host, path, readers.as_ref())).err();
            reply.send_partial(plan, |plan| self.out.and_then(|path| write(plan.into(), &path)).into_iter().chain(unresolved))
        }
    }
}

#[serde_as]
#[derive(Serialize, Deserialize, derive_more::From)]
#[serde(rename_all = "lowercase")]
enum Saved {
    Deployment(Box<Executable>),
    Rollback(rollback::Rollback),
    Removal(Retirement),
    #[from(skip)]
    Sealed {
        environment: Name,
        #[serde_as(as = "Base64")]
        contents: Vec<u8>,
    },
}

impl Saved {
    async fn read(run: &Run, host: &Host, path: &Path) -> Result<Self, DeploymentError> {
        let bytes = run.bounded(async || fs_err::tokio::read(host.root.join(path)).await.map_err(DeploymentError::from)).await?;
        Ok(zirbana::decoding::read(&bytes)?)
    }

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
            Self::Removal(_) if parallel.is_some() =>
                Err(DeploymentError::Destination { name: "parallel".into(), reason: "a removal takes no limit of concurrent operations".into() }),
            Self::Deployment(plan) => deployed(Box::pin(plan.apply(&run.with_parallel(parallel), document, host)).await, reply),
            Self::Rollback(plan) => deployed(Box::pin(plan.restore(&run.with_parallel(parallel), document, host)).await, reply),
            Self::Removal(plan) => match plan.apply(run, document, host).await {
                Ok(applied) => reply.send_partial(applied, |applied| applied.partial().then_some(DeploymentError::Unresolved("removals"))),
                Err(error) => Err(error),
            },
        };
        applied.map_err(|error| error.within(Some(named)))
    }

    const fn environment(&self) -> &Name {
        match self {
            Self::Deployment(plan) => &plan.environment,
            Self::Rollback(plan) => &plan.environment,
            Self::Removal(plan) => &plan.environment,
            Self::Sealed { environment, .. } => environment,
        }
    }
}

async fn sealing(saved: Option<(&Path, &Name)>, run: &Run, document: &Document, host: &Host) -> Result<Option<Readers>, DeploymentError> {
    OptionFuture::from(saved.map(|(_, environment)| inspection::readers(run, document, host, environment))).await.transpose().map(Option::flatten)
}

pub(crate) fn deployed(result: Result<Applied, DeploymentError>, reply: &mut dyn Reply) -> Result<(), DeploymentError> { reply.send_partial(ApplyReport::of(result)?, ApplyReport::into_failure) }

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Delivery {
    #[command(subcommand)]
    pub action: Option<delivery::Action>,
    #[command(flatten)]
    #[serde(default)]
    pub settings: delivery::Settings,
}

#[async_trait(?Send)]
impl Request for Delivery {
    const NAME: &'static str = "delivery";
    const ABOUT: &'static str = "Deliver an exact GitHub revision and reconcile preview lifetimes";
    const EFFECT: Effect = Effect::Replace;
    const REPEATS: bool = true;

    fn environment(&self) -> Option<&Name> { self.settings.environment.as_ref() }

    async fn answer(self, run: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> { Box::pin(delivery::deliver(run, host, self.settings, self.action, reply)).await }
}
