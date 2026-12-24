use core::mem;
use core::net::SocketAddr;
use core::num::NonZero;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::error::ErrorKind;
use clap::{ArgMatches, Args, FromArgMatches, Parser, Subcommand, ValueHint};
use clap_verbosity_flag::{Verbosity, WarnLevel};
use jiff::{SignedDuration, Timestamp};
use zirbana::app::process::Ready;
use zirbana::quantities::{Duration, Size};
use zirbana_deployment::continuity::schedule;
use zirbana_deployment::host::STARTED;
use zirbana_deployment::requests::{Connect, Exec, History, Logs, Request, Visitor, each};
use zirbana_deployment::worker;
use zirbana_telemetry::receive::Limits;

use crate::commands::serve;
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
    pub(crate) project: Project,
    #[command(flatten)]
    pub(crate) verbosity: Verbosity<WarnLevel>,
    #[arg(help = "Filter directives of the events written to stderr, which replace the level `-v` and `-q` set", long_help = None)]
    #[arg(long, env = "ZIRBANA_LOG", hide = true, global = true)]
    pub(crate) log: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct Project {
    #[arg(short = 'C', long, env = "ZIRBANA_DIR", global = true, value_hint = ValueHint::DirPath, help = "Project directory containing the backend definition")]
    pub(crate) directory: Option<PathBuf>,
    #[arg(long = "timeout", env = "ZIRBANA_TIMEOUT", global = true, help = "Maximum time for a project operation")]
    pub(crate) within: Option<Duration>,
    #[arg(long, env = "HOME", global = true, hide = true)]
    pub(crate) home: Option<PathBuf>,
    #[arg(long, env = "PATH", global = true, hide = true, default_value = "")]
    pub(crate) path: OsString,
    #[arg(long, env = STARTED, global = true, hide = true)]
    pub(crate) started: Option<Timestamp>,
}

#[derive(Debug, Args)]
pub(crate) struct Format {
    #[arg(long, global = true, help = "Print each result as compact JSON")]
    json: bool,
}

impl From<Format> for Output {
    fn from(Format { json }: Format) -> Self { if json { Self::Json } else { Self::Text } }
}

// --- [COMMANDS]

#[derive(Subcommand)]
#[command(about = "Each command of the engine", long_about = None)]
pub(crate) enum Command {
    #[command(about = "Run apps and their services locally until interrupted")]
    Up,
    #[command(flatten)]
    Request(Requested),
    #[command(about = Connect::ABOUT)]
    Connect(Connect),
    #[command(about = Logs::ABOUT)]
    Logs(Logs),
    #[command(about = Exec::ABOUT)]
    Exec(Exec),
    #[command(about = "Print the evaluated definition as JSON")]
    Config {
        #[arg(long, help = "Print the engine's definition schema")]
        schema: bool,
    },
    #[command(about = "Renew active lifetimes and remove expired resources and abandoned sessions")]
    Prune {
        #[arg(long, help = "Prune the engine's system folder instead of the user's")]
        system: bool,
    },
    #[command(about = "Serve the project's operations over the Model Context Protocol on standard input and output")]
    Mcp,
    #[command(subcommand, hide = true, about = "Commands a service or library starts")]
    Internal(Internal),
}

pub(crate) struct Requested(pub(crate) Box<dyn FnOnce(Project) -> Result<ExitCode, CliError>>);

impl Subcommand for Requested {
    fn augment_subcommands(command: clap::Command) -> clap::Command {
        let groups = [
            ("state", "Inspect and recover named deployment state"),
            ("backup", "Archive PostgreSQL databases and test their recovery"),
            ("telemetry", "Collect, query and explore deployment telemetry"),
        ];
        let groups = groups.map(|(name, about)| clap::Command::new(name).about(about).subcommand_required(true).arg_required_else_help(true));
        let mut declared = Declared(command.subcommands(groups));
        each(&mut declared);
        declared.add::<Serve>(Serve::NAME, "Serve the dashboard, Prometheus metrics and OpenTelemetry receiver");
        declared.0
    }

    fn augment_subcommands_for_update(command: clap::Command) -> clap::Command { Self::augment_subcommands(command) }

    fn has_subcommand(name: &str) -> bool { Self::augment_subcommands(clap::Command::default()).find_subcommand(name).is_some() }
}

impl FromArgMatches for Requested {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        let mut selected = Selected { matches, request: Err(clap::Error::new(ErrorKind::MissingSubcommand)) };
        each(&mut selected);
        selected.read(Serve::NAME, serve::telemetry);
        selected.request
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> { Self::from_arg_matches(matches).map(|selected| *self = selected) }
}

struct Declared(clap::Command);

impl Declared {
    fn add<A: Args>(&mut self, path: &'static str, about: &'static str) {
        let leaf = |name| A::augment_args(clap::Command::new(name).about(about));
        let command = mem::take(&mut self.0);
        self.0 = match path.split_once(' ') {
            Some((group, name)) => command.mut_subcommand(group, |group| group.subcommand(leaf(name))),
            None => command.subcommand(leaf(path)),
        };
    }
}

impl Visitor for Declared {
    fn visit<R: Request>(&mut self) { self.add::<Report<R>>(R::NAME, R::ABOUT); }
}

struct Selected<'matches> {
    matches: &'matches ArgMatches,
    request: Result<Requested, clap::Error>,
}

impl Selected<'_> {
    fn read<A: Args + 'static>(&mut self, path: &str, operation: impl FnOnce(Project, A) -> Result<ExitCode, CliError> + 'static) {
        if let Some(matches) = path.split(' ').try_fold(self.matches, |matches, name| matches.subcommand_matches(name)) {
            self.request = A::from_arg_matches(matches).map(|arguments| Requested(Box::new(|project| operation(project, arguments))));
        }
    }
}

impl Visitor for Selected<'_> {
    fn visit<R: Request>(&mut self) { self.read(R::NAME, Project::answer::<R>); }
}

#[derive(Debug, Args)]
pub(crate) struct Report<R: Args> {
    #[command(flatten)]
    pub(crate) request: R,
    #[command(flatten)]
    pub(crate) format: Format,
}

#[derive(Debug, Args)]
pub(crate) struct Serve {
    #[command(flatten)]
    pub(crate) history: History,
    #[arg(long, default_value = "127.0.0.1:4318")]
    pub(crate) bind: SocketAddr,
    #[arg(long, default_value_t = Limits::default().body_bytes, value_parser = body_size, help = "Maximum encoded and decoded OTLP body size")]
    pub(crate) request_bytes: NonZero<u32>,
    #[arg(long, default_value_t = Limits::default().requests, help = "Maximum concurrent ingestion and query requests")]
    pub(crate) in_flight: NonZero<u16>,
    #[arg(long, help = "Time for one exporter to send its request body")]
    pub(crate) request_timeout: Option<Duration>,
    #[command(flatten)]
    pub(crate) format: Format,
}

impl Serve {
    const NAME: &'static str = "telemetry serve";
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
    },
    #[command(about = "Hold a session for the caller's test runner until standard input closes and answer its fixture requests")]
    Hold,
    #[command(about = "Deliver leased work and accept handler outcomes over standard streams")]
    Work,
    #[command(about = "Wait until a started service answers its readiness check")]
    Ready {
        #[arg(help = "The service's name in its manager")]
        name: String,
        #[arg(help = "The daemon's `keep.ready` as JSON")]
        ready: Ready<NonZero<u16>>,
    },
    #[command(about = "Move committed outbox rows of each PostgreSQL database to their home queue")]
    OutboxRelay {
        #[arg(long, env = worker::VARIABLE)]
        encoded: String,
    },
    #[command(about = "Archive the PostgreSQL databases of this machine")]
    Backup {
        #[arg(long, env = schedule::VARIABLE)]
        encoded: String,
    },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn body_size(text: &str) -> Result<NonZero<u32>, Box<dyn core::error::Error + Send + Sync>> {
    let Size(bytes) = text.parse()?;
    Ok(NonZero::<u32>::try_from(bytes)?)
}
