use core::fmt;
use core::num::NonZero;
use std::path::PathBuf;

use itertools::Itertools;
use serde::Serialize;
use uuid::Uuid;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::processors;
use zirbana_deployment::local::Session;
use zirbana_deployment::rollback::Rollback;
use zirbana_deployment::{bindings, inspection, plan, retirement, rollback, rollout};
use zirbana_document::definition::Document;
use zirbana_document::names::Name;
use zirbana_state::unit::{Holder, Scope};

use crate::error::CliError;
use crate::invocation::{EnvironmentReport, EnvironmentSelection};
use crate::project::Project;
use crate::report::{document, json, output, show, show_partial};

#[derive(Debug, clap::Subcommand, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub(crate) enum Deployment {
    #[command(about = "Show the retirement plan or retire the selected resources")]
    Retire {
        #[arg(required_unless_present = "plan", conflicts_with = "plan", help = "The named environment to plan")]
        environment: Option<Name>,
        #[arg(long, help = "Retire the selected resources")]
        apply: bool,
        #[arg(long, conflicts_with = "plan", help = "Select all workloads instead of obsolete resources")]
        workloads: bool,
        #[arg(long, conflicts_with_all = ["apply", "plan"], value_hint = clap::ValueHint::FilePath, help = "Save a reviewable retirement plan")]
        out: Option<PathBuf>,
        #[arg(long, requires = "apply", value_hint = clap::ValueHint::FilePath, help = "Use a saved retirement plan")]
        plan: Option<PathBuf>,
        #[arg(long, help = "Print the report as JSON")]
        json: bool,
    },
    #[command(about = "Plan or restore an earlier retained release")]
    Rollback {
        #[arg(required_unless_present = "plan", conflicts_with = "plan", help = "The named environment")]
        environment: Option<Name>,
        #[arg(long, value_name = "UUID", conflicts_with = "plan", help = "Select a revision instead of the last applied predecessor")]
        to: Option<Uuid>,
        #[arg(long, help = "Restore the retained workloads and route")]
        apply: bool,
        #[arg(long, conflicts_with_all = ["apply", "plan"], value_hint = clap::ValueHint::FilePath, help = "Save a reviewable rollback plan")]
        out: Option<PathBuf>,
        #[arg(long, requires = "apply", value_hint = clap::ValueHint::FilePath, help = "Use a saved rollback plan")]
        plan: Option<PathBuf>,
        #[arg(long, help = "Print the report as JSON")]
        json: bool,
    },
    #[command(about = "Show placement, observed resources and proposed changes without applying them")]
    Plan(EnvironmentReport),
    #[command(about = "Apply the declaration locally or on the environment's machines")]
    Apply {
        #[arg(long, help = "Maximum concurrent operations. Defaults to the controller's available processors")]
        parallel: Option<NonZero<usize>>,
        #[command(flatten)]
        report: EnvironmentReport,
    },
    #[command(about = "Release the claim on a unit of state after the previous holder has stopped")]
    Unlock {
        unit: Scope,
        #[arg(long, help = "Print the result as JSON")]
        json: bool,
    },
    #[command(about = "Run apps and their services locally until interrupted")]
    Up,
    #[command(about = "Generate the app interfaces and print the backend document")]
    Emit {
        #[arg(long, conflicts_with = "schema", help = "Print the evaluated declaration without writing app interfaces")]
        check: bool,
        #[arg(long, help = "Print the engine's declaration schema")]
        schema: bool,
    },
}

impl Deployment {
    pub(crate) fn run(self, project: &Project) -> Result<(), CliError> {
        let invocation = <&'static str>::from(&self);
        match self {
            Self::Retire { environment, apply, workloads, out, plan, json } => project.run(invocation, async |run, _, declaration, host| {
                let plan = match (plan, environment) {
                    (Some(path), None) => run.bounded(async || retirement::Retirement::load(&host.root.join(path)).await).await?,
                    (None, Some(environment)) => run.bounded(async || retirement::plan(declaration, &environment, host, retirement_selection(workloads)).await).await?,
                    (Some(_), Some(_)) | (None, None) => return Err(CliError::RetirementSelection),
                };
                if apply {
                    let applied = plan.apply(run, declaration, host).await?;
                    show_partial(&applied, json, applied.partial(), "retirement operations")
                } else {
                    let saved = out.map(|path| plan.save(&host.root.join(path))).transpose().map_err(CliError::from);
                    let printed = show(&plan, json);
                    CliError::multiple([saved.err(), printed.err()].into_iter().flatten().chain(plan.partial().then_some(CliError::Partial("retirement observations"))))
                }
            }),
            Self::Rollback { environment, to, apply, out, plan, json } => project.run(invocation, async |run, _, declaration, host| {
                let plan = match (plan, environment) {
                    (Some(path), None) => run.bounded(async || Rollback::load(&host.root.join(path)).await).await?,
                    (None, Some(environment)) => rollback::plan(run, declaration, &environment, host, to).await?,
                    (Some(_), Some(_)) | (None, None) => return Err(CliError::RollbackSelection),
                };
                if !apply {
                    let saved = out.map(|path| plan.save(&host.root.join(path))).transpose().map_err(CliError::from);
                    CliError::multiple(saved.err().into_iter().chain(show(&plan, json).err()))
                } else {
                    (!json).then(|| show(&plan, false)).transpose()?;
                    let revision = plan.apply(run, declaration, host).await?;
                    show(&RollbackApplied { plan, revision }, json)
                }
            }),
            Self::Plan(EnvironmentReport { environment: EnvironmentSelection { environment }, json }) => project.run(invocation, async |run, _, declaration, host| {
                let plan = plan::inspect(run, declaration, &environment, host).await?;
                let printed = show(&plan, json);
                CliError::multiple(printed.err().into_iter().chain(plan.partial().then(|| DeploymentError::PartialPlan(Box::new(plan)).into())))
            }),
            Self::Apply { parallel, report: EnvironmentReport { environment: EnvironmentSelection { environment }, json } } => project.run(invocation, async |run, _, declaration, host| {
                let ((), failure) = report_apply(rollout::apply(run, declaration, &environment, parallel, host).await, |report| show(&report, json))?;
                failure.map_or(Ok(()), Err)
            }),
            Self::Unlock { unit, json } => project.run(invocation, async |run, _, declaration, host| {
                let removed = inspection::unlock(run, declaration, host, &unit).await?;
                show(&Unlocked { unit, removed }, json)
            }),
            Self::Up => project.run(invocation, async |run, _, declaration, host| {
                let files = run.bounded(async || bindings::generate(&declaration.apps, host).await).await?;
                let session = run.bounded(async || Session::start(declaration, host, processors()?).await).await?;
                let files = files.iter().format_with("", |path, line| line(&format_args!("file {}\n", path.display())));
                let processes = session.processes().iter().format_with("", |answer, line| line(&format_args!("{answer}\n")));
                output(format_args!("{}{files}{processes}", session.services()))?;
                Ok(session.hold(run).await?)
            }),
            Self::Emit { schema: true, .. } => json(&Document::schema(), false),
            Self::Emit { check, schema: false } => project.run(invocation, async |run, written, declaration, host| {
                futures::future::OptionFuture::from((!check).then(async || run.bounded(async || bindings::generate(&declaration.apps, host).await).await)).await.transpose()?;
                document(&written.bytes)
            }),
        }
    }
}

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum ApplicationReport<'report> {
    Applied(&'report rollout::Applied),
    PartialPlan(&'report zirbana_deployment::report::Plan),
}

impl fmt::Display for ApplicationReport<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Applied(applied) => write!(out, "{applied}"),
            Self::PartialPlan(plan) => write!(out, "{plan}"),
        }
    }
}

pub(crate) fn report_apply<T>(outcome: Result<rollout::Applied, DeploymentError>, emit: impl FnOnce(ApplicationReport<'_>) -> Result<T, CliError>) -> Result<(T, Option<CliError>), CliError> {
    let (result, failure) = match outcome {
        Err(DeploymentError::PartialPlan(plan)) => (emit(ApplicationReport::PartialPlan(&plan)), Some(DeploymentError::PartialPlan(plan).into())),
        Err(error) => return Err(error.into()),
        Ok(applied) => (emit(ApplicationReport::Applied(&applied)), applied.into_result().err().map(CliError::from)),
    };
    match (result, failure) {
        (Ok(result), failure) => Ok((result, failure)),
        (Err(error), None) => Err(error),
        (Err(error), Some(failure)) => Err(CliError::Multiple(Box::new(nonempty_collections::nev![error, failure]))),
    }
}

pub(crate) const fn retirement_selection(workloads: bool) -> retirement::Selection {
    if workloads { retirement::Selection::Workloads } else { retirement::Selection::Obsolete }
}

#[derive(Serialize)]
pub(crate) struct RollbackApplied {
    pub(crate) plan: Rollback,
    pub(crate) revision: zirbana_state::unit::Revision,
}

impl fmt::Display for RollbackApplied {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { writeln!(out, "Restored release {} as {}", self.plan.target(), self.revision) }
}

#[derive(Serialize)]
pub(crate) struct Unlocked {
    pub(crate) unit: Scope,
    pub(crate) removed: Option<Holder>,
}

impl fmt::Display for Unlocked {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let unit = &self.unit;
        match &self.removed {
            Some(Holder { user, host, engine, command, started }) =>
                writeln!(out, "lock {unit}: removed\n  user: {user}\n  host: {host}\n  engine: {engine}\n  command: {command}\n  started: {started}"),
            None => writeln!(out, "lock {unit}: absent"),
        }
    }
}
