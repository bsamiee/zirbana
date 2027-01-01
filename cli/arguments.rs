use std::{ffi::OsString, path::PathBuf, process::ExitCode, sync::LazyLock};

use clap::{Arg, ArgAction, ArgMatches, Args, FromArgMatches, Parser, Subcommand, ValueEnum, ValueHint, error::ErrorKind};
use clap_verbosity_flag::{Verbosity, WarnLevel};
use futures::future::LocalBoxFuture;
use itertools::Itertools;
use jiff::Timestamp;
use serde_json::Value;
use tokio::sync::OnceCell;
use tracing_subscriber::filter::EnvFilter;
use zirbana::quantities::Duration;
use zirbana_deployment::definition::Language;
use zirbana_deployment::requests::{Invocation, Kind, Operation, OperationResult, Visitor, each};
use zirbana_deployment::{DeploymentError, FailureClass};

use crate::service::ServiceCommand;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OPTIONS]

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

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum ProgressFormat {
    Text,
    Json,
    None,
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

pub(crate) struct RegisteredCommand(pub(crate) Box<dyn FnOnce(&ProjectOptions, EnvFilter) -> Result<ExitCode, DeploymentError>>);

impl RegisteredCommand {
    pub(crate) async fn invoke(project: &ProjectOptions, id: &str) -> OperationResult<Value> {
        let invoked = match REGISTRATIONS.0.iter().find(|registration| registration.id == id) {
            Some(registration) => (registration.invoke)(project).await,
            None => Err(DeploymentError::reported(FailureClass::Refused, format!("no operation `{id}`"))),
        };
        invoked.unwrap_or_else(|error| Invocation::from(error).into_result())
    }
}

impl Subcommand for RegisteredCommand {
    fn augment_subcommands(command: clap::Command) -> clap::Command {
        let grouped = REGISTRATIONS.0.iter().unique_by(|registration| registration.name.split(' ').next()).map(|first| match first.name.split_once(' ') {
            None => (first.arguments)(clap::Command::new(first.name)),
            Some((group, _)) => {
                let members = REGISTRATIONS.0.iter().filter_map(|member| Some((member.name.strip_prefix(group)?.strip_prefix(' ')?, member))).collect_vec();
                let about = members.iter().map(|(word, _)| word).join(", ");
                let members = members.into_iter().map(|(word, member)| (member.arguments)(clap::Command::new(word)));
                clap::Command::new(group).about(about).subcommand_required(true).arg_required_else_help(true).subcommands(members)
            }
        });
        command.subcommands(grouped)
    }

    fn augment_subcommands_for_update(command: clap::Command) -> clap::Command { Self::augment_subcommands(command) }
    fn has_subcommand(name: &str) -> bool { REGISTRATIONS.0.iter().any(|registration| registration.name.split(' ').next() == Some(name)) }
}

impl FromArgMatches for RegisteredCommand {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        let selected = REGISTRATIONS.0.iter().find_map(|registration| Some((registration, registration.name.split(' ').try_fold(matches, ArgMatches::subcommand_matches)?)));
        let (registration, matches) = selected.ok_or_else(|| clap::Error::new(ErrorKind::MissingSubcommand))?;
        (registration.parse)(matches)
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> { Self::from_arg_matches(matches).map(|selected| *self = selected) }
}

struct Registration {
    name: &'static str,
    id: &'static str,
    arguments: fn(clap::Command) -> clap::Command,
    parse: fn(&ArgMatches) -> Result<RegisteredCommand, clap::Error>,
    invoke: fn(&ProjectOptions) -> LocalBoxFuture<'_, Result<OperationResult<Value>, DeploymentError>>,
}

struct Registrations(Vec<Registration>);

impl Visitor for Registrations {
    fn operation<O: Operation>(&mut self) {
        const JSON: &str = "shared.json";
        self.0.push(Registration {
            name: O::NAME,
            id: O::ID,
            arguments: |command| {
                let json = || Arg::new(JSON).long("json").global(true).action(ArgAction::SetTrue).help("Print each result as compact JSON");
                O::augment_args(command.about(O::ABOUT)).args((O::KIND != Kind::Process).then(json))
            },
            parse: |matches| {
                let is_json = matches!(matches.try_get_one::<bool>(JSON), Ok(Some(true)));
                O::from_arg_matches(matches).map(|operation| RegisteredCommand(Box::new(move |project, filter| project.perform(operation, is_json, filter))))
            },
            invoke: |project| Box::pin(project.invoke::<O>()),
        });
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

static REGISTRATIONS: LazyLock<Registrations> = LazyLock::new(|| {
    let mut registrations = Registrations(Vec::new());
    each(&mut registrations);
    registrations
});
