use core::net::SocketAddr;
use core::num::NonZero;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::error::ErrorKind;
use clap::{ArgAction, ArgMatches, Args, FromArgMatches, Parser, Subcommand, ValueHint};
use clap_verbosity_flag::{Verbosity, WarnLevel};
use jiff::{SignedDuration, Timestamp};
use zirbana::app::process::Ready;
use zirbana::decoding::read;
use zirbana::quantities::{Duration, Size};
use zirbana_deployment::requests::telemetry::History;
use zirbana_deployment::requests::{self, Answer, Reply, Request, Visitor, each};
use zirbana_deployment::{DeploymentError, Language, worker};
use zirbana_telemetry::receive::Limits;
use zirbana_terminal::program::ignore_broken_pipe;

use crate::commands::serve;
use crate::errors::CliError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Parser)]
#[command(about = "Plan, deploy and operate a backend from one definition", long_about = None)]
#[command(name = env!("CARGO_BIN_NAME"), version)]
pub(crate) struct Arguments {
    #[command(subcommand)]
    pub(crate) command: Command,
    #[command(flatten)]
    pub(crate) project: Project,
    #[command(flatten)]
    pub(crate) verbosity: Verbosity<WarnLevel>,
    #[arg(help = "Filter directives of the events written to stderr, which replace the level `-v` and `-q` set", long_help = None)]
    #[arg(long, env = "ZIRBANA_LOG", hide = true, global = true)]
    pub(crate) log: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct Project {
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
    Request(Requested),
    #[command(about = "Serve the project's operations over the Model Context Protocol on standard input and output")]
    Mcp,
    #[command(subcommand, hide = true, about = "Commands a service or library starts")]
    Internal(Internal),
}

pub(crate) struct Requested(pub(crate) Box<dyn FnOnce(Project) -> Result<ExitCode, CliError>>);

impl Subcommand for Requested {
    fn augment_subcommands(command: clap::Command) -> clap::Command {
        let groups = [
            ("daemon", "Inspect and restart installed daemons"),
            ("state", "Inspect and recover named deployment state"),
            ("backup", "Archive databases and key-value stores and test their recovery"),
            ("telemetry", "Collect, query and explore deployment telemetry"),
        ];
        let operations = Operation::all();
        let groups = groups.map(|(name, about)| clap::Command::new(name).about(about).display_order(operations.len()).subcommand_required(true).arg_required_else_help(true));
        operations.into_iter().fold(command.subcommands(groups), |held, Operation { path, about, arguments, .. }| match path.split_once(' ') {
            Some((group, name)) => held.mut_subcommand(group, |group| group.subcommand(arguments(clap::Command::new(name).about(about)))),
            None => held.subcommand(arguments(clap::Command::new(path).about(about))),
        })
    }

    fn augment_subcommands_for_update(command: clap::Command) -> clap::Command { Self::augment_subcommands(command) }

    fn has_subcommand(name: &str) -> bool { Operation::all().iter().any(|operation| operation.path.split(' ').next() == Some(name)) }
}

impl FromArgMatches for Requested {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        let selected = |operation: Operation| Some((operation.read)(operation.path.split(' ').try_fold(matches, |held, name| held.subcommand_matches(name))?));
        Operation::all().into_iter().find_map(selected).unwrap_or_else(|| Err(clap::Error::new(ErrorKind::MissingSubcommand)))
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> { Self::from_arg_matches(matches).map(|selected| *self = selected) }
}

struct Operation {
    path: &'static str,
    about: &'static str,
    arguments: fn(clap::Command) -> clap::Command,
    read: Box<dyn Fn(&ArgMatches) -> Result<Requested, clap::Error>>,
}

impl Operation {
    fn new<A: Args + 'static>(path: &'static str, about: &'static str, run: fn(Project, A) -> Result<ExitCode, CliError>) -> Self {
        let read = move |matches: &ArgMatches| A::from_arg_matches(matches).map(|arguments| Requested(Box::new(move |project| run(project, arguments))));
        Self { path, about, arguments: A::augment_args, read: Box::new(read) }
    }

    fn all() -> Vec<Self> {
        let mut listed = Listed(vec![Self::new("telemetry serve", "Serve the dashboard, Prometheus metrics and OpenTelemetry receiver", serve::telemetry)]);
        each(&mut listed);
        listed.0
    }
}

struct Listed(Vec<Operation>);

impl Visitor for Listed {
    fn request<R: Request>(&mut self) { self.0.push(Operation::new(R::NAME, R::ABOUT, Project::answer::<R>)); }

    fn command<C: requests::Command>(&mut self) { self.0.push(Operation::new(C::NAME, C::ABOUT, Project::attach::<C>)); }
}

#[derive(Debug, Args)]
pub(crate) struct Report<R: Args> {
    #[command(flatten)]
    pub(crate) request: R,
    #[command(flatten)]
    pub(crate) output: Output,
}

#[derive(Debug, Clone, Copy, Default, Args)]
pub(crate) struct Output {
    #[arg(long, global = true, help = "Print each result as compact JSON")]
    pub(crate) json: bool,
}

impl Reply for Output {
    fn send(&mut self, value: &dyn Answer) -> Result<(), DeploymentError> {
        let text = if self.json { format!("{}\n", serde_json::to_string(value)?) } else { value.to_string() };
        let mut out = io::stdout().lock();
        ignore_broken_pipe(out.write_all(text.as_bytes()).and_then(|()| out.flush())).map_err(|source| DeploymentError::from(source).during("print the result"))
    }
}

#[derive(Debug, Args)]
pub(crate) struct Serve {
    #[command(flatten)]
    pub(crate) history: History,
    #[arg(long, default_value = "127.0.0.1:4318")]
    pub(crate) bind: SocketAddr,
    #[arg(long, default_value_t = Limits::default().body_bytes, value_parser = body_size, help = "Maximum encoded and decoded OTLP body size")]
    pub(crate) request_bytes: NonZero<u32>,
    #[arg(long, default_value_t = Limits::default().requests, help = "Exports in work at once, and queries as many again. Others wait")]
    pub(crate) in_flight: NonZero<u16>,
    #[arg(long, help = "Time one export or query may take, its wait included")]
    pub(crate) request_timeout: Option<Duration>,
    #[arg(
        long,
        value_name = "DESTINATION",
        help = "Owe what is received to the collector of this shell's OTEL_EXPORTER_OTLP_* variables, and send what waits for this destination. `metrics --otlp` names its own backend/environment"
    )]
    pub(crate) otlp: Option<String>,
    #[command(flatten)]
    pub(crate) output: Output,
}

// --- [SERVICES]

#[derive(Debug, Subcommand)]
pub(crate) enum Internal {
    #[command(about = "Count the connections holding each session key and remove a key's objects once its last closes")]
    Leases {
        #[arg(long, default_value = "10s", help = "Delay before removing objects after the last connection closes")]
        grace: SignedDuration,
        #[arg(long, default_value = "1m", help = "Delay before exiting with no active keys or removals")]
        idle: SignedDuration,
        #[arg(long, env = "ZIRBANA_REAPER", default_value_t = true, action = ArgAction::Set, help = "Run a container holding the Docker socket that removes session objects once this process is gone")]
        reaper: bool,
    },
    #[command(about = "Hold a session for the caller's test runner until standard input closes and answer its fixture requests")]
    Hold,
    #[command(about = "Deliver leased work and accept handler outcomes over standard streams")]
    Work,
    #[command(about = "Wait until a started service answers its readiness check")]
    Ready {
        #[arg(help = "The service's name in its manager")]
        name: String,
        #[arg(value_parser = answering, help = "The daemon's `keep.ready` as JSON")]
        ready: Ready<NonZero<u16>>,
    },
    #[command(about = "Relay committed outbox rows or archive the PostgreSQL databases of this machine")]
    Maintain {
        #[arg(long, env = worker::VARIABLE, hide_env_values = true)]
        encoded: String,
    },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn answering(text: &str) -> Result<Ready<NonZero<u16>>, Box<dyn core::error::Error + Send + Sync>> { Ok(read::<Ready>(text.as_bytes())?.at(None).ok_or("its request names no port to ask")?) }

fn body_size(text: &str) -> Result<NonZero<u32>, Box<dyn core::error::Error + Send + Sync>> {
    let Size(bytes) = text.parse()?;
    Ok(NonZero::<u32>::try_from(bytes)?)
}
