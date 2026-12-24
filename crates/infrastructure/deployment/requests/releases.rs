use core::fmt;
use core::num::NonZero;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use clap::{ArgGroup, ValueHint};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::LOCAL;

use super::{Reply, Request, defined};
use crate::host::{Host, Run};
use crate::plan::{Executable, Target};
use crate::retirement::{Retirement, Selection};
use crate::rollout::ApplyReport;
use crate::{DeploymentError, delivery, rollback};

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait(?Send)]
pub trait Proposal: Request {
    type Plan: Serialize + DeserializeOwned + fmt::Display;

    const REVIEW_ABOUT: &'static str;
    const APPLY: &'static str;
    const APPLY_ABOUT: &'static str;

    async fn propose(self, run: &mut Run, document: &Document, host: &Host) -> Result<Self::Plan, DeploymentError>;

    #[must_use]
    fn unresolved(_: &Self::Plan) -> Option<DeploymentError> { None }

    async fn apply_plan(plan: Self::Plan, run: &mut Run, document: &Document, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError>;
}

#[derive(Debug, clap::Args)]
pub struct Generate;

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

    async fn answer(self, lifetime: &mut Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        defined(lifetime, host, async |run, definition| {
            let document = definition.document();
            let files = run.bounded(async || crate::configuration::write(&document.backend, &document.apps, host).await).await?;
            reply.send(&GeneratedFiles { files })
        })
        .await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    #[arg(default_value = LOCAL, help = "The environment")]
    #[serde(default)]
    pub environment: Target,
    #[arg(long, value_hint = ValueHint::FilePath, help = "Save an executable deployment plan")]
    #[serde(skip)]
    pub out: Option<PathBuf>,
}

#[async_trait(?Send)]
impl Request for Plan {
    const NAME: &'static str = "plan";
    const ABOUT: &'static str = "Show placement, observed resources and proposed changes without applying them";

    async fn answer(self, lifetime: &mut Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        defined(lifetime, host, async |run, definition| {
            let plan = crate::plan::inspect(run, definition.document(), &self.environment, host).await?;
            let sent = reply.send(&plan).err();
            let result = match self.out {
                _ if plan.partial() => Err(DeploymentError::PartialPlan(Box::new(plan))),
                None => Ok(()),
                Some(path) => match plan.executable {
                    Some(executable) => save(host, &path, &executable),
                    None => Err(DeploymentError::Unsupported {
                        target: plan.environment,
                        reason: "saving a plan requires existing SSH machines, digest-pinned apps and PostgreSQL. \
                                 Builds, queues, streams, extra containers, daemons, backups, infrastructure and traffic changes require a fresh plan"
                            .into(),
                    }),
                },
            };
            DeploymentError::all(sent.into_iter().chain(result.err()))
        })
        .await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
#[schemars(extend("not" = json!({ "required": ["environment", "plan"] })))]
pub struct Apply {
    #[arg(help = "The environment. Defaults to local")]
    pub environment: Option<Target>,
    #[arg(long = "plan", conflicts_with = "environment", value_hint = ValueHint::FilePath, value_name = "FILE", help = "Apply or resume a saved deployment")]
    #[serde(skip)]
    pub file: Option<PathBuf>,
    #[arg(skip)]
    #[schemars(with = "Option<Map<String, Value>>", description = "The executable object from a named plan. Omit environment when supplying a plan.")]
    pub plan: Option<Box<Executable>>,
    #[arg(long, help = "Maximum concurrent operations. Defaults to the controller's available processors")]
    #[schemars(description = "Maximum concurrent operations. Defaults to the controller's available processors")]
    pub parallel: Option<NonZero<usize>>,
}

#[async_trait(?Send)]
impl Request for Apply {
    const NAME: &'static str = "apply";
    const ABOUT: &'static str = "Apply the definition locally or on the environment's machines";

    async fn answer(self, lifetime: &mut Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        let saved = match (self.file, self.plan) {
            (None, plan) => plan,
            (Some(path), None) => Some(load(lifetime, host, &path).await?),
            (Some(_), Some(_)) => return Err(DeploymentError::Destination { name: "plan".into(), reason: "supply a single deployment plan".into() }),
        };
        defined(lifetime, host, async |run, definition| {
            let document = definition.document();
            let applied = ApplyReport::of(match (self.environment, saved) {
                (None, Some(plan)) => Box::pin(plan.apply(run, document, host, self.parallel)).await,
                (environment, None) => Box::pin(crate::rollout::apply(run, document, &environment.unwrap_or_default(), self.parallel, host)).await,
                (Some(_), Some(_)) => Err(DeploymentError::Destination { name: "plan".into(), reason: "the saved plan already names its environment".into() }),
            })?;
            let sent = reply.send(&applied).err();
            DeploymentError::all(sent.into_iter().chain(applied.into_failure()))
        })
        .await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Rollback {
    #[arg(required = false, help = "The named environment")]
    pub environment: Name,
    #[arg(long, requires = "environment", value_name = "UUID", help = "Select a revision instead of the last applied predecessor")]
    #[schemars(description = "Select a revision instead of the last applied predecessor")]
    pub to: Option<Uuid>,
}

#[async_trait(?Send)]
impl Proposal for Rollback {
    type Plan = rollback::Rollback;

    const REVIEW_ABOUT: &'static str = "Plan or restore an earlier retained release";
    const APPLY: &'static str = "rollback apply";
    const APPLY_ABOUT: &'static str = "Apply a reviewed plan to restore a retained release";

    async fn propose(self, run: &mut Run, document: &Document, host: &Host) -> Result<Self::Plan, DeploymentError> { rollback::plan(run, document, &self.environment, host, self.to).await }

    async fn apply_plan(plan: Self::Plan, run: &mut Run, document: &Document, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        reply.send(&plan.restore(run, document, host).await?)
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
#[schemars(extend(
    "if" = json!({ "required": ["workloads"], "properties": { "workloads": { "const": true } } }),
    "then" = json!({ "properties": { "delete": { "maxItems": 0 } } })
))]
pub struct Destroy {
    #[arg(required = false, help = "The named environment")]
    pub environment: Name,
    #[arg(long, requires = "environment", help = "Select all workloads instead of obsolete resources")]
    #[schemars(description = "Select all workloads instead of obsolete resources")]
    #[serde(default)]
    pub workloads: bool,
    #[arg(long, requires = "environment", value_name = "RESOURCE", conflicts_with = "workloads", help = "Delete the data of an undeclared resource the plan keeps, named as it prints it")]
    #[schemars(description = "Undeclared resources whose data is deleted, named as the plan prints them")]
    #[serde(default)]
    pub delete: Vec<String>,
}

#[async_trait(?Send)]
impl Proposal for Destroy {
    type Plan = Retirement;

    const REVIEW_ABOUT: &'static str = "Plan or remove the resources an environment no longer declares";
    const APPLY: &'static str = "destroy apply";
    const APPLY_ABOUT: &'static str = "Apply a reviewed removal plan against its recorded state basis";

    async fn propose(self, run: &mut Run, document: &Document, host: &Host) -> Result<Self::Plan, DeploymentError> {
        let selection = match (self.workloads, self.delete) {
            (false, data) => Selection::Obsolete { data: data.into_iter().collect() },
            (true, data) if data.is_empty() => Selection::Workloads,
            (true, _) => return Err(DeploymentError::Destination { name: self.environment.to_string(), reason: "choose all workloads or name obsolete data to delete".to_owned() }),
        };
        run.bounded(async || crate::retirement::plan(document, &self.environment, host, selection).await).await
    }

    fn unresolved(plan: &Self::Plan) -> Option<DeploymentError> { plan.partial().then_some(DeploymentError::Unresolved("removal observations")) }

    async fn apply_plan(plan: Self::Plan, run: &mut Run, document: &Document, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        let applied = plan.apply(run, document, host).await?;
        reply.send_partial(&applied, applied.partial().then_some(DeploymentError::Unresolved("removals")))
    }
}

macro_rules! proposals {
    ($($request:ty => $name:literal, $about:literal);+ $(;)?) => {$(
        #[async_trait(?Send)]
        impl Request for $request {
            const NAME: &'static str = $name;
            const ABOUT: &'static str = $about;

            async fn answer(self, run: &mut Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
                Review { selection: Some(self), apply: false, out: None, plan: None }.answer(run, host, reply).await
            }
        }
    )+};
}

proposals! {
    Rollback => "rollback", "Read the actions that would restore a retained release";
    Destroy => "destroy", "Read which resources would be removed, without removing them";
}

fn save(host: &Host, path: &Path, plan: &impl Serialize) -> Result<(), DeploymentError> { Ok(zirbana_filesystem::replace(&host.root.join(path), 0o600, serde_json::to_vec_pretty(plan)?.as_slice())?) }

async fn load<T: DeserializeOwned>(run: &mut Run, host: &Host, path: &Path) -> Result<T, DeploymentError> {
    let bytes = run.bounded(async || fs_err::tokio::read(host.root.join(path)).await.map_err(DeploymentError::from)).await?;
    Ok(zirbana::decoding::read(&bytes)?)
}

#[derive(Debug, clap::Args)]
#[command(group(ArgGroup::new("reviewed").required(true).args(["environment", "plan"])))]
pub struct Review<P: Proposal + clap::Args> {
    #[command(flatten)]
    selection: Option<P>,
    #[arg(long, help = "Apply the reviewed plan")]
    apply: bool,
    #[arg(long, conflicts_with_all = ["apply", "plan"], value_hint = ValueHint::FilePath, help = "Save the plan for review")]
    out: Option<PathBuf>,
    #[arg(long, requires = "apply", value_hint = ValueHint::FilePath, help = "Use a saved plan")]
    plan: Option<PathBuf>,
}

#[async_trait(?Send)]
impl<P: Proposal + clap::Args> Request for Review<P> {
    const NAME: &'static str = P::NAME;
    const ABOUT: &'static str = P::REVIEW_ABOUT;

    async fn answer(self, lifetime: &mut Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        let Self { selection, apply, out, plan } = self;
        match (selection, plan) {
            (None, Some(path)) => Box::pin(ApplyPlan::<P> { plan: load(lifetime, host, &path).await? }.answer(lifetime, host, reply)).await,
            (Some(selection), None) =>
                defined(lifetime, host, async |run, definition| {
                    let document = definition.document();
                    let reviewed = Box::pin(selection.propose(run, document, host)).await?;
                    if apply {
                        Box::pin(P::apply_plan(reviewed, run, document, host, reply)).await
                    } else {
                        let saved = out.map(|path| save(host, &path, &reviewed)).transpose().err();
                        reply.send_partial(&reviewed, saved.into_iter().chain(P::unresolved(&reviewed)))
                    }
                })
                .await,
            _ => Err(DeploymentError::Destination { name: "plan".to_owned(), reason: "name one environment or one saved plan".to_owned() }),
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, bound = "")]
#[schemars(bound = "")]
pub struct ApplyPlan<P: Proposal> {
    #[schemars(with = "Map<String, Value>", description = "Plan returned by the corresponding review operation")]
    pub plan: P::Plan,
}

#[async_trait(?Send)]
impl<P: Proposal> Request for ApplyPlan<P> {
    const NAME: &'static str = P::APPLY;
    const ABOUT: &'static str = P::APPLY_ABOUT;

    async fn answer(self, lifetime: &mut Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        defined(lifetime, host, async |run, definition| Box::pin(P::apply_plan(self.plan, run, definition.document(), host, reply)).await).await
    }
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

#[async_trait(?Send)]
impl Request for Delivery {
    const NAME: &'static str = "delivery";
    const ABOUT: &'static str = "Deliver an exact GitHub revision and reconcile preview lifetimes";
    const REPEATS: bool = true;

    async fn answer(self, run: &mut Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        let within = run.limit();
        Box::pin(delivery::deliver(run, host, within, self.settings, self.action, |event| reply.send(event))).await
    }
}
