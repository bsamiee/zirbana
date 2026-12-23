use core::iter;
use std::os::unix::process::CommandExt;
use std::process::ExitCode;
use std::{env, io};

use itertools::Itertools;
use jiff::Timestamp;
use secrecy::SecretString;
use zirbana::project::Document;
use zirbana_deployment::continuity::{self, BackupError, Database};
use zirbana_deployment::host::{Engine, Host, Run, STARTED, processors};
use zirbana_deployment::plan::{self, Target};
use zirbana_deployment::rollback::{self, Rollback};
use zirbana_deployment::rollout::{self, ApplyReport};
use zirbana_deployment::{Definition, DeploymentError, configuration, delivery, inspection, metrics, observation, retirement};
use zirbana_machine::docker::{GROUP, with_group};
use zirbana_terminal::program::{Runtime, log};

use crate::arguments::{Arguments, Backup, Command, DatabaseSelection, EnvironmentReport, EnvironmentSelection, NamedReport, Project, SavedPlan, State};
use crate::errors::{Action, CliError};
use crate::output::{json, print, report, show, text};

mod access;
mod internal;
mod mcp;
mod telemetry;
mod up;

// --- [TYPES] ---------------------------------------------------------------------------

impl Project {
    fn host(self) -> Result<Host, CliError> {
        let credential = |name| env::var(name).ok().filter(|value| !value.is_empty()).map(SecretString::from);
        Ok(Host {
            root: fs_err::canonicalize(self.directory.unwrap_or_else(|| ".".into())).map_err(|source| CliError::Io { action: Action::Directory, source })?,
            home: self.home.ok_or(CliError::MissingHome)?.components().collect(),
            path: self.path,
            engine: engine()?,
            auth_config: credential(zirbana_registry::AuthConfig::VARIABLE),
            doppler_token: credential(zirbana_deployment::accounts::credentials::DOPPLER_TOKEN),
            started: self.started.unwrap_or_else(Timestamp::now),
        })
    }

    fn run<T>(self, command: &'static str, operation: impl AsyncFnOnce(&mut Run, &Document, &Host) -> Result<T, DeploymentError>) -> Result<T, CliError> {
        self.evaluate(command, async |run, definition, host| operation(run, definition.document(), host).await)
    }

    fn evaluate<T>(self, command: &'static str, operation: impl AsyncFnOnce(&mut Run, &Definition, &Host) -> Result<T, DeploymentError>) -> Result<T, CliError> {
        let within = self.within;
        let host = self.host()?;
        blocked(async {
            let mut run = Run::new(command, host.started).with_signals()?;
            let definition = Definition::load(&mut run, &host, within).await?;
            Ok(operation(&mut run, &definition, &host).await.map_err(|error| definition.with_source(error))?)
        })
    }
}

impl DatabaseSelection {
    fn database(self) -> Option<Database> { self.instance.zip(self.database).map(|(instance, name)| Database { instance, name }) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn execute(Arguments { command, project, verbosity, log: directives }: Arguments) -> Result<ExitCode, CliError> {
    log(verbosity.tracing_level_filter(), directives.as_deref())?;
    let started = project.started.unwrap_or_else(Timestamp::now);
    match dispatch(command, Project { started: Some(started), ..project }) {
        Err(CliError::Deployment(DeploymentError::Regroup)) => Err(CliError::Io { action: Action::Regroup, source: regroup(started) }),
        finished => finished,
    }
}

fn engine() -> Result<Engine, CliError> { env::current_exe().and_then(Engine::read).map_err(|source| CliError::Io { action: Action::Engine, source }) }

fn regroup(started: Timestamp) -> io::Error {
    let grouped = env::current_exe().and_then(|engine| {
        let invocation = iter::chain([engine.into_os_string()], env::args_os().skip(1));
        with_group(GROUP, env::var_os("PATH").as_deref(), invocation).map_err(io::Error::other)
    });
    grouped.map_or_else(core::convert::identity, |mut command| command.env(STARTED, started.to_string()).exec())
}

fn dispatch(command: Command, project: Project) -> Result<ExitCode, CliError> {
    match command {
        Command::Connect { name, environment: EnvironmentSelection { environment }, command } => return access::connect(project, &name, &environment, &command),
        Command::Exec { app, command } => return access::exec(project, &app, &command),
        Command::Logs(logs) => access::logs(project, logs),
        Command::Up => up::up(project),
        Command::Generate => project.run("generate", async |run, document, host| {
            let files = run.bounded(async || configuration::write(&document.backend, &document.apps, host).await).await?;
            text(files.iter().format_with("", |path, line| line(&format_args!("{}\n", path.display()))))
        }),
        Command::Config { schema: true } => Ok(json(&Document::schema())?),
        Command::Config { schema: false } => project.evaluate("config", async |_, definition, _| print(definition.bytes())),
        Command::Plan(EnvironmentReport { selection: EnvironmentSelection { environment }, json }) => project.run("plan", async |run, document, host| {
            let plan = plan::inspect(run, document, &environment, host).await?;
            let printed = show(&plan, json).err();
            DeploymentError::all(printed.into_iter().chain(plan.partial().then(|| DeploymentError::PartialPlan(Box::new(plan)))))
        }),
        Command::Apply { parallel, report: EnvironmentReport { selection: EnvironmentSelection { environment }, json } } => project.run("apply", async |run, document, host| {
            let applied = ApplyReport::of(rollout::apply(run, document, &environment, parallel, host).await)?;
            let printed = show(&applied, json).err();
            DeploymentError::all(printed.into_iter().chain(applied.into_failure()))
        }),
        Command::Rollback { plan, to } => rollback(project, plan, to),
        Command::Destroy { plan, workloads: true, .. } => destroy(project, plan, retirement::Selection::Workloads),
        Command::Destroy { plan, workloads: false, delete } => destroy(project, plan, retirement::Selection::Obsolete { data: delete.into_iter().collect() }),
        Command::State(command) => state(project, command),
        Command::Backup(command) => backup(project, command),
        Command::Delivery { action, settings, json } => {
            let within = project.within;
            let host = project.host()?;
            blocked(async {
                let mut run = Run::new("delivery", host.started).with_signals()?;
                Ok(Box::pin(delivery::deliver(&mut run, &host, within, settings, action, |event| show(event, json))).await?)
            })
        }
        Command::Metrics { otlp, retain, history, report: EnvironmentReport { selection: EnvironmentSelection { environment }, json } } => project.run("metrics", async |run, document, host| {
            let sampled = metrics::collect(run, document, &environment, host).await?;
            let printed = show(&sampled, json);
            let retained = retain.then(|| (history.path(host), history.retention()));
            let published = observation::publish(run, &sampled, document, &environment, retained, otlp).await;
            let failures = [printed, published].into_iter().filter_map(Result::err);
            DeploymentError::all(failures.chain(sampled.has_failures().then_some(DeploymentError::PartialMetrics)))
        }),
        Command::Telemetry(command) => telemetry::execute(project, *command),
        Command::Cost { report: NamedReport { environment, json }, billed_from, billed_until } => project.run("cost", async |run, document, host| {
            let dates = billed_from.zip(billed_until).map(|(start, end)| start..end);
            let target = Target::Named(environment);
            let costs = run.bounded(async || observation::cost::read(document, &target, host, processors()?, dates).await).await?;
            report(&costs, json, costs.partial().then_some(DeploymentError::Unresolved("cost observations")))
        }),
        Command::Prune { system } => internal::prune(project, system),
        Command::Mcp => mcp::serve(project),
        Command::Internal(command) => internal::execute(project, command),
    }
    .map(|()| ExitCode::SUCCESS)
}

fn blocked<T>(work: impl Future<Output = Result<T, CliError>>) -> Result<T, CliError> { Runtime::Current.block_on(work).map_err(|source| CliError::Io { action: Action::Runtime, source })? }

// --- [RELEASES]

fn rollback(project: Project, SavedPlan { environment, apply, out, plan, json }: SavedPlan, to: Option<uuid::Uuid>) -> Result<(), CliError> {
    project.run("rollback", async |run, document, host| {
        let plan = match (plan, environment) {
            (Some(path), _) => run.bounded(async || Rollback::load(&host.root.join(path)).await).await?,
            (None, Some(environment)) => rollback::plan(run, document, &environment, host, to).await?,
            (None, None) => return Err(unselected()),
        };
        if apply {
            (!json).then(|| show(&plan, false)).transpose()?;
            show(&plan.restore(run, document, host).await?, json)
        } else {
            report(&plan, json, out.and_then(|path| plan.save(&host.root.join(path)).err()))
        }
    })
}

fn destroy(project: Project, SavedPlan { environment, apply, out, plan, json }: SavedPlan, selection: retirement::Selection) -> Result<(), CliError> {
    project.run("destroy", async |run, document, host| {
        let plan = match (plan, environment) {
            (Some(path), _) => run.bounded(async || retirement::Retirement::load(&host.root.join(path)).await).await?,
            (None, Some(environment)) => run.bounded(async || retirement::plan(document, &environment, host, selection).await).await?,
            (None, None) => return Err(unselected()),
        };
        if apply {
            let applied = plan.apply(run, document, host).await?;
            report(&applied, json, applied.partial().then_some(DeploymentError::Unresolved("removals")))
        } else {
            let saved = out.and_then(|path| plan.save(&host.root.join(path)).err());
            let failures = saved.into_iter().chain(plan.partial().then_some(DeploymentError::Unresolved("removal observations")));
            report(&plan, json, DeploymentError::all(failures).err())
        }
    })
}

fn unselected() -> DeploymentError { DeploymentError::Destination { name: "plan".to_owned(), reason: "name an environment or a saved plan".to_owned() } }

// --- [RECORDS]

fn state(project: Project, command: State) -> Result<(), CliError> {
    match command {
        State::Inspect(NamedReport { environment, json }) => project.run("state inspect", async |run, document, host| show(&inspection::inspect(run, document, host, &environment).await?, json)),
        State::History { report: NamedReport { environment, json }, limit } =>
            project.run("state history", async |run, document, host| show(&inspection::history(run, document, host, &environment, limit).await?, json)),
        State::Repair { report: NamedReport { environment, json }, machine } => project.run("state repair", async |run, document, host| {
            let repaired = Box::pin(inspection::repair(run, document, host, &environment, machine.as_ref())).await?;
            report(&repaired, json, repaired.partial().then_some(DeploymentError::Unresolved("state recovery operations")))
        }),
        State::Adopt { report: NamedReport { environment, json }, machine } =>
            project.run("state adopt", async |run, document, host| show(&Box::pin(inspection::adopt(run, document, host, &environment, &machine)).await?, json)),
        State::Unlock { environment, json } => project.run("state unlock", async |run, document, host| show(&inspection::unlock(run, document, host, environment).await?, json)),
    }
}

fn backup(project: Project, command: Backup) -> Result<(), CliError> {
    match command {
        Backup::Create { report: NamedReport { environment, json }, database } =>
            project.run("backup create", async |run, document, host| match Box::pin(continuity::backup(run, document, &environment, host, database.database().as_ref())).await {
                Err(DeploymentError::Backup(BackupError::Independent(backups))) => report(&backups, json, Some(DeploymentError::Unresolved("database backups"))),
                backups => show(&backups?, json),
            }),
        Backup::List { report: NamedReport { environment, json }, database } =>
            project.run("backup list", async |run, document, host| show(&continuity::backups(run, document, &environment, host, database.database().as_ref()).await?, json)),
        Backup::Test { environment, instance, database, archive, live, machine, json } => project.run("backup test", async |run, document, host| {
            let recovered = match (live, environment, instance.zip(database)) {
                (Some(request), environment, _) => continuity::recover(run, document, &environment, host, &request).await?,
                (None, Target::Named(environment), Some((instance, name))) => continuity::verify(run, document, &environment, host, &Database { instance, name }, archive, machine.as_ref()).await?,
                (None, ..) => return Err(DeploymentError::Destination { name: "archive".to_owned(), reason: "name a deployed environment, its service and database".to_owned() }),
            };
            show(&recovered, json)
        }),
    }
}
