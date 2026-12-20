use core::{fmt, num::NonZero};

use itertools::Itertools;
use serde::Serialize;
use uuid::Uuid;
use zirbana_deployment::error::DeploymentError;
use zirbana_deployment::host::processors;
use zirbana_deployment::local::LocalSession;
use zirbana_deployment::{bindings, continuity, inspection, plan, retirement, rollback, rollout};
use zirbana_document::definition::Document;
use zirbana_document::names::Name;
use zirbana_state::address::StateUnit;
use zirbana_state::bucket::Holder;

use crate::error::CliError;
use crate::invocation::{EnvironmentReport, EnvironmentSelection, NamedReport};
use crate::project::Project;
use crate::report::{document, output, show, write};

#[derive(Debug, clap::Subcommand, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub(crate) enum Deployment {
    #[command(about = "Restore a PostgreSQL snapshot in isolation and compare it to its source")]
    Recover {
        #[arg(help = "Database request in app.request form")]
        request: String,
        #[command(flatten)]
        report: EnvironmentReport,
    },
    #[command(about = "Show the retirement plan or retire the selected resources")]
    Retire {
        #[command(flatten)]
        report: NamedReport,
        #[arg(long, help = "Retire the selected resources")]
        apply: bool,
        #[arg(long, help = "Select all workloads instead of obsolete resources")]
        workloads: bool,
    },
    #[command(about = "Plan or restore an earlier retained release")]
    Rollback {
        #[command(flatten)]
        report: NamedReport,
        #[arg(long, value_name = "UUID", help = "Select a revision instead of the last applied predecessor")]
        to: Option<Uuid>,
        #[arg(long, help = "Restore the retained workloads and route")]
        apply: bool,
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
        unit: StateUnit,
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
            Self::Recover { request, report: EnvironmentReport { environment: EnvironmentSelection { environment }, json } } =>
                project.run(invocation, async |run, _, declaration, host| show(&continuity::recover(run, declaration, &environment, host, &request).await?, json)),
            Self::Retire { report: NamedReport { environment, json }, apply, workloads } => project.run(invocation, async |run, _, declaration, host| {
                let selection = match workloads { true => retirement::Selection::Workloads, false => retirement::Selection::Obsolete };
                let plan = run.bounded(async || retirement::plan(declaration, &environment, host, selection).await).await?;
                let partial = match apply {
                    true => {
                        let applied = plan.apply(run, declaration, host).await?;
                        show(&applied, json)?;
                        applied.partial()
                    }
                    false => {
                        show(&plan, json)?;
                        plan.partial()
                    }
                };
                (!partial).then_some(()).ok_or(CliError::Partial("retirement operations"))
            }),
            Self::Rollback { report: NamedReport { environment, json }, to, apply } => project.run(invocation, async |run, _, declaration, host| {
                let plan = run.bounded(async || rollback::plan(declaration, &environment, host, to).await).await?;
                match apply {
                    false => show(&plan, json),
                    true => {
                        (!json).then(|| show(&plan, false)).transpose()?;
                        let restored = plan.apply(run).await?;
                        write(&restored, json, format_args!("Restored release {} as {restored}\n", plan.target()))
                    }
                }
            }),
            Self::Plan(EnvironmentReport { environment: EnvironmentSelection { environment }, json }) => project.run(invocation, async |run, _, declaration, host| {
                let plan = plan::inspect(run, declaration, &environment, host).await?;
                show(&plan, json)?;
                (!plan.partial()).then_some(()).ok_or_else(|| DeploymentError::PartialPlan(Box::new(plan)).into())
            }),
            Self::Apply { parallel, report: EnvironmentReport { environment: EnvironmentSelection { environment }, json } } => project.run(invocation, async |run, _, declaration, host| {
                match rollout::apply(run, declaration, &environment, parallel, host).await {
                    Err(DeploymentError::PartialPlan(plan)) => {
                        show(&*plan, json)?;
                        Err(DeploymentError::PartialPlan(plan).into())
                    }
                    result => {
                        let applied = result?;
                        show(&applied, json)?;
                        Ok(applied.into_result()?)
                    }
                }
            }),
            Self::Unlock { unit, json } => project.run(invocation, async |run, _, declaration, _| {
                let lock = inspection::unlock(run, declaration, &unit).await?;
                #[derive(Serialize)]
                struct Unlocked<'a> { unit: &'a StateUnit, removed: Option<&'a Holder> }
                let text = fmt::from_fn(|out| match &lock {
                    Some(Holder { user, host, engine, command, started }) =>
                        write!(out, "lock {unit}: removed\n  user: {user}\n  host: {host}\n  engine: {engine}\n  command: {command}\n  started: {started}\n"),
                    None => writeln!(out, "lock {unit}: absent"),
                });
                write(&Unlocked { unit: &unit, removed: lock.as_ref() }, json, text)
            }),
            Self::Up => project.run(invocation, async |run, _, declaration, host| {
                let files = bindings::generate(&declaration.apps, &host.home, &host.root)?;
                let mut session = run.bounded(async || LocalSession::start(declaration, host, processors()?).await).await?;
                let files = files.iter().format_with("", |path, line| line(&format_args!("file {}\n", path.display())));
                let processes = session.processes().iter().format_with("", |answer, line| line(&format_args!("{answer}\n")));
                output(format_args!("{}{files}{processes}", session.services()))?;
                Ok(run.held(async || session.wait().await).await?)
            }),
            Self::Emit { schema: true, .. } => write(&Document::schema(), true, ""),
            Self::Emit { check, schema: false } => project.run(invocation, async |_, written, declaration, host| {
                (!check).then(|| bindings::generate(&declaration.apps, &host.home, &host.root)).transpose()?;
                document(&written.bytes)
            }),
        }
    }
}
