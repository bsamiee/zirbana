use core::net::SocketAddr;
use core::num::NonZero;
use std::ffi::OsString;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueHint};
use clap_verbosity_flag::{Verbosity, WarnLevel};
use jiff::{SignedDuration, Timestamp};
use zirbana::app::process::Ready;
use zirbana::quantities::{Duration, Size};
use zirbana_deployment::continuity::schedule;
use zirbana_deployment::host::STARTED;
use zirbana_deployment::requests::{
    Adopt, Apply, BackupCreate, BackupList, BackupTest, Connect, Cost, Daemon, Delivery, Destroy, Exec, Generate, Inspect, Logs, Metrics, Objective, Plan, Probe, Query, ReleaseImport, Repair,
    Request, Retention, Review, Revisions, Rollback, Unlock,
};
use zirbana_deployment::worker;
use zirbana_telemetry::receive::Limits;

use crate::output::Output;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Parser)]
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
pub(crate) struct Report<R: Args> {
    #[command(flatten)]
    pub(crate) request: R,
    #[command(flatten)]
    pub(crate) format: Format,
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

#[derive(Debug, Subcommand)]
#[command(about = "Each command of the engine", long_about = None)]
pub(crate) enum Command {
    #[command(about = "Run apps and their services locally until interrupted")]
    Up,
    #[command(about = Generate::ABOUT)]
    Generate(Report<Generate>),
    #[command(about = "Print the evaluated definition as JSON")]
    Config {
        #[arg(long, help = "Print the engine's definition schema")]
        schema: bool,
    },
    #[command(about = Plan::ABOUT)]
    Plan(Report<Plan>),
    #[command(about = Apply::ABOUT)]
    Apply(Report<Apply>),
    #[command(about = Review::<Rollback>::ABOUT)]
    Rollback(Report<Review<Rollback>>),
    #[command(about = Review::<Destroy>::ABOUT)]
    Destroy(Report<Review<Destroy>>),
    #[command(about = Connect::ABOUT)]
    Connect(Connect),
    #[command(about = Logs::ABOUT)]
    Logs(Logs),
    #[command(about = Daemon::ABOUT)]
    Daemon(Report<Daemon>),
    #[command(about = Exec::ABOUT)]
    Exec(Exec),
    #[command(subcommand, about = "Inspect and recover named deployment state")]
    State(State),
    #[command(subcommand, about = "Archive PostgreSQL databases and test their recovery")]
    Backup(Backup),
    #[command(about = Delivery::ABOUT)]
    Delivery(Report<Delivery>),
    #[command(about = Metrics::ABOUT)]
    Metrics(Report<Metrics>),
    #[command(subcommand, about = "Collect, query and explore deployment telemetry")]
    Telemetry(Telemetry),
    #[command(about = Cost::ABOUT)]
    Cost(Report<Cost>),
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

#[derive(Debug, Subcommand)]
pub(crate) enum State {
    #[command(about = Inspect::ABOUT)]
    Inspect(Report<Inspect>),
    #[command(about = Revisions::ABOUT)]
    History(Report<Revisions>),
    #[command(about = Repair::ABOUT)]
    Repair(Report<Repair>),
    #[command(about = Adopt::ABOUT)]
    Adopt(Report<Adopt>),
    #[command(about = Unlock::ABOUT)]
    Unlock(Report<Unlock>),
}

#[derive(Debug, Subcommand)]
pub(crate) enum Backup {
    #[command(about = BackupCreate::ABOUT)]
    Create(Report<BackupCreate>),
    #[command(about = BackupList::ABOUT)]
    List(Report<BackupList>),
    #[command(about = BackupTest::ABOUT)]
    Test(Report<BackupTest>),
}

#[derive(Debug, Subcommand)]
pub(crate) enum Telemetry {
    #[command(about = Query::ABOUT)]
    Query(Box<Report<Query>>),
    #[command(about = Probe::ABOUT)]
    Probe(Box<Report<Probe>>),
    #[command(about = Objective::ABOUT)]
    Slo(Box<Report<Objective>>),
    #[command(about = "Serve the dashboard, Prometheus metrics and OpenTelemetry receiver")]
    Serve(Serve),
    #[command(about = ReleaseImport::ABOUT)]
    Releases(Report<ReleaseImport>),
    #[command(about = Retention::ABOUT)]
    Retention(Report<Retention>),
}

#[derive(Debug, Args)]
pub(crate) struct Serve {
    #[arg(long, help = "SQLite observation database. Defaults to `ZIRBANA_OBSERVATIONS`, then the engine's user store")]
    pub(crate) history: Option<PathBuf>,
    #[arg(long, default_value = "127.0.0.1:4318")]
    pub(crate) bind: SocketAddr,
    #[arg(long, default_value_t = Limits::default().body_bytes, value_parser = body_size, help = "Maximum encoded and decoded OTLP body size")]
    pub(crate) request_bytes: NonZero<u32>,
    #[arg(long, default_value_t = Limits::default().requests, help = "Maximum concurrent ingestion and query requests")]
    pub(crate) in_flight: NonZero<u16>,
    #[arg(long, help = "Time to receive and store one request")]
    pub(crate) request_timeout: Option<Duration>,
    #[command(flatten)]
    pub(crate) format: Format,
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
