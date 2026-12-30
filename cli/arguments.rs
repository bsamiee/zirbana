use core::fmt::{self, Display};
use std::ffi::OsString;
use std::io::{self, Write};
use std::{path::PathBuf, process::ExitCode, sync::LazyLock};

use clap::{ArgMatches, Args, FromArgMatches, Parser, Subcommand, ValueEnum, ValueHint, error::ErrorKind};
use clap_verbosity_flag::{Verbosity, WarnLevel};
use futures::future::LocalBoxFuture;
use itertools::{Either, Itertools};
use jiff::Timestamp;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::OnceCell;
use zirbana::quantities::Duration;
use zirbana_deployment::definition::Language;
use zirbana_deployment::requests::{Answer, Kind, Operation, OperationResult, Surface, Visitor, each};
use zirbana_deployment::{Cancel, DeploymentError, Failure, FailureClass};
use zirbana_terminal::process::{ExitStatus, ignore_closed};

use crate::errors::CliError;
use crate::output::Output;
use crate::service::ServiceCommand;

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
    #[arg(id = "shared.log", long = "log", env = "ZIRBANA_LOG", hide = true, global = true, value_name = "FILTER")]
    pub(crate) log: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct ProjectOptions {
    #[arg(id = "shared.directory", short = 'C', long = "directory", env = "ZIRBANA_DIR", global = true, value_name = "DIRECTORY", value_hint = ValueHint::DirPath)]
    #[arg(help = format!("Start looking for {} in this folder, then its parents. Defaults to the current folder", Language::value_variants().iter().format(" or ")))]
    pub(crate) directory: Option<PathBuf>,
    #[arg(id = "shared.definition", long = "definition", global = true, value_name = "FILE", value_hint = ValueHint::FilePath)]
    #[arg(help = "Use a compiled definition, as `config` prints it, whose paths start in the folder of `-C`. `-` reads it from standard input")]
    pub(crate) definition: Option<CompiledDefinition>,
    #[arg(id = "shared.timeout", long = "timeout", env = "ZIRBANA_TIMEOUT", global = true, value_name = "TIME", help = "Maximum time for a project operation")]
    pub(crate) within: Option<Duration>,
    #[arg(id = "shared.progress", long = "progress", global = true, value_enum, value_name = "FORMAT", help = "Show what an operation is doing as text or JSON, or hide it")]
    pub(crate) progress: Option<ProgressFormat>,
    #[arg(id = "shared.home", long = "home", global = true, value_name = "DIRECTORY", hide = true)]
    pub(crate) home: Option<PathBuf>,
    #[arg(id = "shared.started", long = "started", global = true, value_name = "TIME", hide = true, default_value_t = Timestamp::now())]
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
    pub(crate) fn execute(self, project: &ProjectOptions, output: &Output) -> Result<ExitCode, CliError> { (self.0)(project, output) }

    pub(crate) async fn invoke(project: &ProjectOptions, id: &str) -> OperationResult<Value> {
        match REGISTRATIONS.0.iter().find(|registration| registration.id == id) {
            Some(registration) => (registration.invoke)(project).await,
            None => OperationResult::Failed { failure: Box::new(Failure::diagnostic(FailureClass::Refused, format!("no operation `{id}`"))) },
        }
    }
}

impl Subcommand for RegisteredCommand {
    fn augment_subcommands(command: clap::Command) -> clap::Command { command.subcommands(subcommands(REGISTRATIONS.0.iter().map(|registration| (registration.name, registration)))) }

    fn augment_subcommands_for_update(command: clap::Command) -> clap::Command { Self::augment_subcommands(command) }

    fn has_subcommand(name: &str) -> bool { REGISTRATIONS.0.iter().any(|registration| registration.name.split(' ').next() == Some(name)) }
}

impl FromArgMatches for RegisteredCommand {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        let selected = REGISTRATIONS.0.iter().filter_map(|registration| {
            let words = registration.name.split(' ');
            Some((words.clone().count(), registration, words.clone().try_fold(matches, ArgMatches::subcommand_matches)?))
        });
        let (_, registration, matches) = selected.max_by_key(|(depth, ..)| *depth).ok_or_else(|| clap::Error::new(ErrorKind::MissingSubcommand))?;
        (registration.parse)(matches)
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> { Self::from_arg_matches(matches).map(|selected| *self = selected) }
}

struct Registration {
    name: &'static str,
    id: &'static str,
    about: &'static str,
    arguments: fn(clap::Command) -> clap::Command,
    parse: fn(&ArgMatches) -> Result<RegisteredCommand, clap::Error>,
    invoke: fn(&ProjectOptions) -> LocalBoxFuture<'_, OperationResult<Value>>,
}

struct Registrations(Vec<Registration>);

impl Visitor for Registrations {
    fn operation<O: Operation>(&mut self) {
        self.0.push(Registration {
            name: O::NAME,
            id: O::ID,
            about: O::ABOUT,
            arguments: |command| match <O::Answer<'static> as Answer>::KIND {
                Kind::Process => O::augment_args(command),
                Kind::Single | Kind::List | Kind::Watch { .. } => OutputFormat::augment_args(O::augment_args(command)),
            },
            parse: |matches| {
                let format = match <O::Answer<'static> as Answer>::KIND {
                    Kind::Process => OutputFormat::default(),
                    Kind::Single | Kind::List | Kind::Watch { .. } => OutputFormat::from_arg_matches(matches)?,
                };
                O::from_arg_matches(matches).map(|operation| RegisteredCommand(Box::new(move |project, output| project.perform(operation, output, format))))
            },
            invoke: |project| Box::pin(project.invoke::<O>()),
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

#[derive(Debug, Clone, Copy, Default, Args)]
pub(crate) struct OutputFormat {
    #[arg(id = "shared.json", long = "json", global = true, help = "Print each result as compact JSON")]
    pub(crate) json: bool,
}

impl Surface for OutputFormat {
    fn report(&mut self, report: &(impl Serialize + Display)) -> Result<(), DeploymentError> {
        if self.json { print_result(format_args!("{}\n", serde_json::to_string(report)?)) } else { print_result(format_args!("{report}")) }
    }

    fn ended(&mut self, _: Result<ExitStatus, Cancel>) {}
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn subcommands<'held>(registered: impl IntoIterator<Item = (&'static str, &'held Registration)>) -> Vec<clap::Command> {
    let words = registered.into_iter().enumerate().map(|(position, (path, registration))| {
        let (word, rest) = path.split_once(' ').map_or((path, None), |(word, rest)| (word, Some(rest)));
        (word, (position, rest, registration))
    });
    let ordered = words.into_group_map().into_iter().sorted_unstable_by_key(|(_, held)| held.first().map(|(position, ..)| *position));
    ordered
        .map(|(word, held)| {
            let (own, nested): (Vec<_>, Vec<_>) = held.into_iter().partition_map(|(_, rest, registration)| rest.map_or(Either::Left(registration), |rest| Either::Right((rest, registration))));
            let (command, nested) = (clap::Command::new(word), subcommands(nested));
            match own.as_slice() {
                [registration, ..] => (registration.arguments)(command.about(registration.about)).subcommands(nested),
                [] => command.about(nested.iter().map(clap::Command::get_name).join(", ")).subcommand_required(true).arg_required_else_help(true).subcommands(nested),
            }
        })
        .collect()
}

pub(crate) fn print_result(result: fmt::Arguments<'_>) -> Result<(), DeploymentError> {
    let mut out = io::stdout().lock();
    ignore_closed(out.write_fmt(result).and_then(|()| out.flush())).map_err(|source| DeploymentError::from(source).during("print the result"))
}

// --- [COMPOSITION] ---------------------------------------------------------------------

static REGISTRATIONS: LazyLock<Registrations> = LazyLock::new(|| {
    let mut registrations = Registrations(Vec::new());
    each(&mut registrations);
    registrations
});
