use core::fmt::{self, Display};
use std::ffi::OsString;
use std::io::{self, Write};
use std::{path::PathBuf, process::ExitCode, sync::LazyLock};

use clap::{ArgMatches, Args, FromArgMatches, Parser, Subcommand, ValueEnum, ValueHint, error::ErrorKind};
use clap_verbosity_flag::{Verbosity, WarnLevel};
use futures::future::LocalBoxFuture;
use itertools::Itertools;
use jiff::Timestamp;
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use zirbana::quantities::Duration;
use zirbana_deployment::definition::Language;
use zirbana_deployment::requests::{self, Failure, OperationResult, Reply, Request, Visitor, each};
use zirbana_deployment::{DeploymentError, FailureClass};
use zirbana_terminal::capture::Capture;
use zirbana_terminal::process::ignore_closed;

use crate::commands::servers::{TelemetryServer, telemetry};
use crate::commands::service::ServiceCommand;
use crate::errors::CliError;
use crate::output::Output;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Parser)]
#[command(about = "Plan, deploy and operate a backend from one definition", long_about = None)]
#[command(name = env!("CARGO_BIN_NAME"), version)]
pub(crate) struct Arguments {
    #[command(subcommand)]
    pub(crate) command: Command,
    #[command(flatten)]
    pub(crate) project: ProjectOptions,
    #[command(flatten)]
    pub(crate) verbosity: Verbosity<WarnLevel>,
    #[arg(help = "Filter directives of the events written to stderr, which replace the level `-v` and `-q` set", long_help = None)]
    #[arg(long, env = "ZIRBANA_LOG", hide = true, global = true)]
    pub(crate) log: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct ProjectOptions {
    #[arg(short = 'C', long, env = "ZIRBANA_DIR", global = true, value_hint = ValueHint::DirPath)]
    #[arg(help = format!("Start looking for {} in this folder, then its parents. Defaults to the current folder", Language::value_variants().iter().format(" or ")))]
    pub(crate) directory: Option<PathBuf>,
    #[arg(long, global = true, value_name = "FILE", value_hint = ValueHint::FilePath)]
    #[arg(help = "Use a compiled definition, as `config` prints it, whose paths start in the folder of `-C`. `-` reads it from standard input")]
    pub(crate) definition: Option<CompiledDefinition>,
    #[arg(long = "timeout", env = "ZIRBANA_TIMEOUT", global = true, help = "Maximum time for a project operation")]
    pub(crate) within: Option<Duration>,
    #[arg(long, global = true, value_enum, help = "Show what an operation is doing as text or JSON, or hide it")]
    pub(crate) progress: Option<ProgressFormat>,
    #[arg(long, global = true, hide = true)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long, global = true, hide = true, default_value_t = Timestamp::now())]
    pub(crate) started: Timestamp,
    #[arg(skip)]
    pub(crate) input: OnceCell<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub(crate) enum CompiledDefinition {
    Input,
    File(PathBuf),
}

impl From<OsString> for CompiledDefinition {
    fn from(text: OsString) -> Self { Some(text).filter(|text| text != "-").map_or(Self::Input, |file| Self::File(file.into())) }
}

// --- [COMMANDS]

#[derive(Subcommand)]
pub(crate) enum Command {
    #[command(flatten)]
    Registered(RegisteredCommand),
    #[command(about = "Serve the project's operations over the Model Context Protocol on standard input and output")]
    Mcp,
    #[command(name = "internal", subcommand, hide = true, about = "Commands a service or library starts")]
    Service(ServiceCommand),
}

impl Command {
    pub(crate) const fn reads_requests(&self) -> bool {
        match self {
            Self::Mcp | Self::Service(ServiceCommand::AlertRequest { .. } | ServiceCommand::Hold | ServiceCommand::Operation { .. } | ServiceCommand::Work) => true,
            Self::Registered(_)
            | Self::Service(ServiceCommand::Controller { .. } | ServiceCommand::Leases { .. } | ServiceCommand::Maintain { .. } | ServiceCommand::Ready { .. } | ServiceCommand::Run { .. }) => false,
        }
    }
}

pub(crate) struct RegisteredCommand(Box<dyn FnOnce(&ProjectOptions, &Output) -> Result<ExitCode, CliError>>);

impl RegisteredCommand {
    fn parse_with<A: Args + 'static>(matches: &ArgMatches, execute: fn(&ProjectOptions, &Output, A) -> Result<ExitCode, CliError>) -> Result<Self, clap::Error> {
        A::from_arg_matches(matches).map(|arguments| Self(Box::new(move |project, output| execute(project, output, arguments))))
    }

    pub(crate) fn execute(self, project: &ProjectOptions, output: &Output) -> Result<ExitCode, CliError> { (self.0)(project, output) }

    pub(crate) async fn invoke(project: &ProjectOptions, name: &str) -> OperationResult<Value> {
        match REGISTRATIONS.0.iter().find(|registration| registration.path == name).and_then(|registration| registration.invoke) {
            Some(invoke) => invoke(project).await,
            None => OperationResult::Failed { failure: Box::new(Failure::diagnostic(FailureClass::Refused, format!("no operation named `{name}`"))) },
        }
    }
}

impl Subcommand for RegisteredCommand {
    fn augment_subcommands(command: clap::Command) -> clap::Command {
        let groups = REGISTRATIONS
            .0
            .iter()
            .map(|&Registration { path, about, arguments, .. }| {
                let (group, name) = path.split_once(' ').map_or((None, path), |(group, name)| (Some(group), name));
                (group, arguments(clap::Command::new(name).about(about)))
            })
            .into_group_map();
        command.subcommands(groups.into_iter().sorted_unstable_by_key(|(group, _)| *group).flat_map(|(group, commands)| match group {
            None => commands,
            Some(name) => vec![clap::Command::new(name).about(commands.iter().map(clap::Command::get_name).join(", ")).subcommand_required(true).arg_required_else_help(true).subcommands(commands)],
        }))
    }

    fn augment_subcommands_for_update(command: clap::Command) -> clap::Command { Self::augment_subcommands(command) }

    fn has_subcommand(name: &str) -> bool { REGISTRATIONS.0.iter().any(|registration| registration.path.split(' ').next() == Some(name)) }
}

impl FromArgMatches for RegisteredCommand {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        let parse_selected = |registration: &Registration| registration.path.split(' ').try_fold(matches, ArgMatches::subcommand_matches).map(registration.parse);
        REGISTRATIONS.0.iter().find_map(parse_selected).unwrap_or_else(|| Err(clap::Error::new(ErrorKind::MissingSubcommand)))
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> { Self::from_arg_matches(matches).map(|selected| *self = selected) }
}

struct Registration {
    path: &'static str,
    about: &'static str,
    arguments: fn(clap::Command) -> clap::Command,
    parse: fn(&ArgMatches) -> Result<RegisteredCommand, clap::Error>,
    invoke: Option<fn(&ProjectOptions) -> LocalBoxFuture<'_, OperationResult<Value>>>,
}

struct Registrations(Vec<Registration>);

impl Visitor for Registrations {
    fn request<R: Request>(&mut self) {
        self.0.push(Registration {
            path: R::NAME,
            about: R::ABOUT,
            arguments: RequestArguments::<R>::augment_args,
            parse: |matches| RegisteredCommand::parse_with(matches, ProjectOptions::answer::<R>),
            invoke: Some(|project| Box::pin(project.invoke(requests::invoke::<R>))),
        });
    }

    fn command<C: requests::Command>(&mut self) {
        self.0.push(Registration {
            path: C::NAME,
            about: C::ABOUT,
            arguments: C::augment_args,
            parse: |matches| RegisteredCommand::parse_with(matches, ProjectOptions::attach::<C>),
            invoke: Some(|project| {
                Box::pin(project.invoke(async |command: C, run, host| {
                    let encode = |execution| json!(execution);
                    command.capture(run, host, Capture::default).await.map(encode).map_err(|(error, partial)| (error, partial.map(encode)))
                }))
            }),
        });
    }
}

// --- [OUTPUT]

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum ProgressFormat {
    Text,
    Json,
    None,
}

#[derive(Debug, Args)]
pub(crate) struct RequestArguments<R: Args> {
    #[command(flatten)]
    pub(crate) request: R,
    #[command(flatten)]
    pub(crate) format: OutputFormat,
}

#[derive(Debug, Clone, Copy, Default, Args)]
pub(crate) struct OutputFormat {
    #[arg(long, global = true, help = "Print each result as compact JSON")]
    pub(crate) json: bool,
}

impl OutputFormat {
    pub(crate) fn print(self, value: &impl Display, json: impl FnOnce() -> serde_json::Result<String>) -> Result<(), DeploymentError> {
        self.json.then(json).transpose()?.map_or_else(|| print_result(format_args!("{value}")), |encoded| print_result(format_args!("{encoded}\n")))
    }
}

impl<R: Request> Reply<R> for OutputFormat {
    fn send(&mut self, value: &R::Item<'_>) -> Result<(), DeploymentError> { self.print(value, || R::json(value)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn print_result(result: fmt::Arguments<'_>) -> Result<(), DeploymentError> {
    let mut out = io::stdout().lock();
    ignore_closed(out.write_fmt(result).and_then(|()| out.flush())).map_err(|source| DeploymentError::from(source).during("print the result"))
}

// --- [COMPOSITION] ---------------------------------------------------------------------

static REGISTRATIONS: LazyLock<Registrations> = LazyLock::new(|| {
    let mut registrations = Registrations(vec![Registration {
        path: "telemetry serve",
        about: "Serve the dashboard, Prometheus metrics and OpenTelemetry receiver",
        arguments: TelemetryServer::augment_args,
        parse: |matches| RegisteredCommand::parse_with(matches, telemetry),
        invoke: None,
    }]);
    each(&mut registrations);
    registrations
});
