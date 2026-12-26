use std::io::{self, Write};
use std::{path::PathBuf, process::ExitCode};

use clap::{ArgMatches, Args, FromArgMatches, Parser, Subcommand, ValueHint, error::ErrorKind};
use clap_verbosity_flag::{Verbosity, WarnLevel};
use jiff::Timestamp;
use zirbana::quantities::Duration;
use zirbana_deployment::requests::{self, Answer, Reply, Request, Visitor, each};
use zirbana_deployment::{DeploymentError, Language};
use zirbana_terminal::program::ignore_broken_pipe;

use crate::commands::servers::{TelemetryServer, telemetry};
use crate::{commands::service::ServiceCommand, errors::CliError};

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
    #[arg(help = format!("Folder of the project, which holds `{}` or `{}`. Defaults to the current one", Language::TypeScript.file(), Language::Python.file()))]
    pub(crate) directory: Option<PathBuf>,
    #[arg(long = "timeout", env = "ZIRBANA_TIMEOUT", global = true, help = "Maximum time for a project operation")]
    pub(crate) within: Option<Duration>,
    #[arg(long, global = true, hide = true)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long, global = true, hide = true, default_value_t = Timestamp::now())]
    pub(crate) started: Timestamp,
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

pub(crate) struct RegisteredCommand(Box<dyn FnOnce(&ProjectOptions) -> Result<ExitCode, CliError>>);

impl RegisteredCommand {
    fn parse_with<A: Args + 'static>(matches: &ArgMatches, execute: fn(&ProjectOptions, A) -> Result<ExitCode, CliError>) -> Result<Self, clap::Error> {
        A::from_arg_matches(matches).map(|arguments| Self(Box::new(move |project| execute(project, arguments))))
    }

    pub(crate) fn execute(self, project: &ProjectOptions) -> Result<ExitCode, CliError> { (self.0)(project) }
}

impl Subcommand for RegisteredCommand {
    fn augment_subcommands(command: clap::Command) -> clap::Command {
        let groups = [
            ("daemon", "Inspect and restart installed daemons"),
            ("state", "Inspect and recover named deployment state"),
            ("backup", "Archive databases and key-value stores and test their recovery"),
            ("telemetry", "Collect, query and explore deployment telemetry"),
        ];
        let registrations = Registrations::all();
        let groups = groups.map(|(name, about)| clap::Command::new(name).about(about).display_order(registrations.len()).subcommand_required(true).arg_required_else_help(true));
        registrations.into_iter().fold(command.subcommands(groups), |parent, Registration { path, about, arguments, .. }| match path.split_once(' ') {
            Some((group, name)) => parent.mut_subcommand(group, |group| group.subcommand(arguments(clap::Command::new(name).about(about)))),
            None => parent.subcommand(arguments(clap::Command::new(path).about(about))),
        })
    }

    fn augment_subcommands_for_update(command: clap::Command) -> clap::Command { Self::augment_subcommands(command) }

    fn has_subcommand(name: &str) -> bool { Registrations::all().iter().any(|registration| registration.path.split(' ').next() == Some(name)) }
}

impl FromArgMatches for RegisteredCommand {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        let parse_selected = |Registration { path, parse, .. }| path.split(' ').try_fold(matches, ArgMatches::subcommand_matches).map(parse);
        Registrations::all().into_iter().find_map(parse_selected).unwrap_or_else(|| Err(clap::Error::new(ErrorKind::MissingSubcommand)))
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> { Self::from_arg_matches(matches).map(|selected| *self = selected) }
}

struct Registration {
    path: &'static str,
    about: &'static str,
    arguments: fn(clap::Command) -> clap::Command,
    parse: fn(&ArgMatches) -> Result<RegisteredCommand, clap::Error>,
}

impl Registration {
    const fn new<A: Args>(path: &'static str, about: &'static str, parse: fn(&ArgMatches) -> Result<RegisteredCommand, clap::Error>) -> Self { Self { path, about, arguments: A::augment_args, parse } }
}

struct Registrations(Vec<Registration>);

impl Registrations {
    fn all() -> Vec<Registration> {
        let mut registrations = Self(vec![Registration::new::<TelemetryServer>("telemetry serve", "Serve the dashboard, Prometheus metrics and OpenTelemetry receiver", |matches| {
            RegisteredCommand::parse_with(matches, telemetry)
        })]);
        each(&mut registrations);
        registrations.0
    }
}

impl Visitor for Registrations {
    fn request<R: Request>(&mut self) { self.0.push(Registration::new::<RequestArguments<R>>(R::NAME, R::ABOUT, |matches| RegisteredCommand::parse_with(matches, ProjectOptions::answer::<R>))); }

    fn command<C: requests::Command>(&mut self) { self.0.push(Registration::new::<C>(C::NAME, C::ABOUT, |matches| RegisteredCommand::parse_with(matches, ProjectOptions::attach::<C>))); }
}

// --- [OUTPUT]

#[derive(Debug, Args)]
pub(crate) struct RequestArguments<R: Args> {
    #[command(flatten)]
    pub(crate) request: R,
    #[command(flatten)]
    pub(crate) output: OutputFormat,
}

#[derive(Debug, Clone, Copy, Default, Args)]
pub(crate) struct OutputFormat {
    #[arg(long, global = true, help = "Print each result as compact JSON")]
    json: bool,
}

impl Reply for OutputFormat {
    fn send(&mut self, value: &dyn Answer) -> Result<(), DeploymentError> {
        let text = self.json.then(|| serde_json::to_string(value).map(|line| format!("{line}\n"))).transpose()?.unwrap_or_else(|| value.to_string());
        let mut out = io::stdout().lock();
        ignore_broken_pipe(out.write_all(text.as_bytes()).and_then(|()| out.flush())).map_err(|source| DeploymentError::from(source).during("print the result"))
    }
}
