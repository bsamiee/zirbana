use core::net::SocketAddr;
use core::num::NonZero;
use std::ffi::OsString;
use std::path::PathBuf;

use clap::builder::{PossibleValuesParser, TypedValueParser, ValueParser};
use clap::{ArgGroup, Args, Parser, Subcommand, ValueHint};
use clap_verbosity_flag::{Verbosity, WarnLevel};
use http::{Method, StatusCode};
use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};
use strum::VariantArray;
use url::Url;
use uuid::Uuid;
use zirbana::app::process::Ready;
use zirbana::names::Name;
use zirbana::quantities::{Duration, Size};
use zirbana::reference::LOCAL;
use zirbana_deployment::access::Address;
use zirbana_deployment::continuity::schedule;
use zirbana_deployment::host::STARTED;
use zirbana_deployment::plan::Target;
use zirbana_deployment::requests::{AlertArgument, ArchiveId, HeaderArgument, Moment, ProbeArguments};
use zirbana_deployment::{delivery, observation, worker};
use zirbana_telemetry::storage::QueryKind;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROGRAM]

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

#[derive(Debug, Subcommand)]
#[command(about = "Each command of the engine", long_about = None)]
pub(crate) enum Command {
    #[command(about = "Run apps and their services locally until interrupted")]
    Up,
    #[command(about = "Write each app's typed interface and list the files")]
    Generate,
    #[command(about = "Print the evaluated definition as JSON")]
    Config {
        #[arg(long, help = "Print the engine's definition schema")]
        schema: bool,
    },
    #[command(about = "Show placement, observed resources and proposed changes without applying them")]
    Plan(EnvironmentReport),
    #[command(about = "Apply the definition locally or on the environment's machines")]
    Apply {
        #[arg(long, help = "Maximum concurrent operations. Defaults to the controller's available processors")]
        parallel: Option<NonZero<usize>>,
        #[command(flatten)]
        report: EnvironmentReport,
    },
    #[command(about = "Plan or restore an earlier retained release")]
    Rollback {
        #[command(flatten)]
        plan: SavedPlan,
        #[arg(long, value_name = "UUID", conflicts_with = "plan", help = "Select a revision instead of the last applied predecessor")]
        to: Option<Uuid>,
    },
    #[command(about = "Plan or remove the resources an environment no longer declares")]
    Destroy {
        #[command(flatten)]
        plan: SavedPlan,
        #[arg(long, conflicts_with = "plan", help = "Select all workloads instead of obsolete resources")]
        workloads: bool,
        #[arg(long, value_name = "RESOURCE", conflicts_with_all = ["plan", "workloads"], help = "Delete the data of an undeclared resource the plan keeps, named as it prints it")]
        delete: Vec<String>,
    },
    #[command(about = "Open a machine shell, a service client, or a command inside a deployed container")]
    Connect {
        #[arg(help = "Machine, app.process, app.request, or container name. Prefix a replica with machine/ to select its host")]
        name: Address,
        #[command(flatten)]
        environment: EnvironmentSelection,
        #[arg(last = true, help = "Run this command and its arguments after `--`")]
        command: Vec<OsString>,
    },
    #[command(about = "Stream a deployed app or service's standard output and errors")]
    Logs(Logs),
    #[command(about = "Run a local command with the app's settings and service connections")]
    Exec {
        #[arg(help = "The app whose values the command receives")]
        app: Name,
        #[arg(last = true, required = true, help = "The command and its arguments, after `--`")]
        command: Vec<OsString>,
    },
    #[command(subcommand, about = "Inspect and recover named deployment state")]
    State(State),
    #[command(subcommand, about = "Archive PostgreSQL databases and test their recovery")]
    Backup(Backup),
    #[command(about = "Deliver an exact GitHub revision and reconcile preview lifetimes")]
    Delivery {
        #[command(subcommand)]
        action: Option<delivery::Action>,
        #[command(flatten)]
        settings: delivery::Settings,
        #[arg(long, global = true, help = "Print each result as compact JSON")]
        json: bool,
    },
    #[command(about = "Sample hosts, containers, PostgreSQL, Redis and declared Prometheus endpoints")]
    Metrics {
        #[arg(long, help = "Send samples to an OpenTelemetry collector using its OTLP environment settings")]
        otlp: bool,
        #[arg(long, help = "Store the sample in the local observation history")]
        retain: bool,
        #[command(flatten)]
        history: History,
        #[command(flatten)]
        report: EnvironmentReport,
    },
    #[command(subcommand, about = "Collect, query and explore deployment telemetry")]
    Telemetry(Box<Telemetry>),
    #[command(about = "Report provider catalog tariffs and optional account billing evidence")]
    Cost {
        #[command(flatten)]
        report: NamedReport,
        #[arg(long, requires = "billed_until", help = "Read account billing for a date range starting on this UTC date")]
        billed_from: Option<Date>,
        #[arg(long, requires = "billed_from", help = "End date excluded from account billing reads")]
        billed_until: Option<Date>,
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

// --- [SELECTION]

#[derive(Debug, Args)]
pub(crate) struct EnvironmentSelection {
    #[arg(default_value = LOCAL, help = "The environment")]
    pub(crate) environment: Target,
}

#[derive(Debug, Args)]
pub(crate) struct EnvironmentReport {
    #[command(flatten)]
    pub(crate) selection: EnvironmentSelection,
    #[arg(long, help = "Print the report as JSON")]
    pub(crate) json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct NamedReport {
    #[arg(help = "The named environment")]
    pub(crate) environment: Name,
    #[arg(long, help = "Print the report as JSON")]
    pub(crate) json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct SavedPlan {
    #[arg(required_unless_present = "plan", conflicts_with = "plan", help = "The named environment")]
    pub(crate) environment: Option<Name>,
    #[arg(long, help = "Carry out the plan")]
    pub(crate) apply: bool,
    #[arg(long, conflicts_with_all = ["apply", "plan"], value_hint = ValueHint::FilePath, help = "Save the plan for review")]
    pub(crate) out: Option<PathBuf>,
    #[arg(long, requires = "apply", value_hint = ValueHint::FilePath, help = "Use a saved plan")]
    pub(crate) plan: Option<PathBuf>,
    #[arg(long, help = "Print the report as JSON")]
    pub(crate) json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct DatabaseSelection {
    #[arg(long, requires = "database")]
    pub(crate) instance: Option<Name>,
    #[arg(long, requires = "instance")]
    pub(crate) database: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct Logs {
    #[arg(help = "App.process, app.request, or container name, optionally prefixed with machine/")]
    pub(crate) name: Address,
    #[command(flatten)]
    pub(crate) environment: EnvironmentSelection,
    #[arg(long, short, help = "Continue until the container stops or you interrupt the command")]
    pub(crate) follow: bool,
    #[arg(long, help = "Show only the last N lines before following")]
    pub(crate) tail: Option<usize>,
    #[arg(long, help = "Include the recorded timestamp of each line")]
    pub(crate) timestamps: bool,
    #[arg(long, allow_negative_numbers = true, help = "First timestamp to include, in RFC 3339 or Unix seconds")]
    pub(crate) since: Option<Moment>,
    #[arg(long, allow_negative_numbers = true, help = "Stop at this timestamp, in RFC 3339 or Unix seconds")]
    pub(crate) until: Option<Moment>,
}

// --- [STATE]

#[derive(Debug, Subcommand)]
pub(crate) enum State {
    #[command(about = "Read stored release identities, claims, assignments and operation receipts")]
    Inspect(NamedReport),
    #[command(about = "List retained deployment revisions with the newest first")]
    History {
        #[command(flatten)]
        report: NamedReport,
        #[arg(long, help = "Maximum number of revisions to print")]
        limit: Option<NonZero<usize>>,
    },
    #[command(about = "Settle interrupted operations from their recorded and native evidence")]
    Repair {
        #[command(flatten)]
        report: NamedReport,
        #[arg(long, help = "Limit recovery to this machine and its assigned operations")]
        machine: Option<Name>,
    },
    #[command(about = "Record the native identity of a declared existing machine")]
    Adopt {
        #[command(flatten)]
        report: NamedReport,
        #[arg(help = "The declared machine to adopt")]
        machine: Name,
    },
    #[command(about = "Release the claim on an environment's state after the previous holder has stopped")]
    Unlock {
        #[arg(help = "Environment whose state is claimed")]
        environment: Name,
        #[arg(long, help = "Print the result as JSON")]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum Backup {
    #[command(about = "Capture PostgreSQL databases and publish them to the declared backup bucket")]
    Create {
        #[command(flatten)]
        report: NamedReport,
        #[command(flatten)]
        database: DatabaseSelection,
    },
    #[command(about = "List archives for the environment, including databases removed from the definition")]
    List {
        #[command(flatten)]
        report: NamedReport,
        #[command(flatten)]
        database: DatabaseSelection,
    },
    #[command(about = "Restore an archive or a live database into a temporary PostgreSQL instance and compare its inventory")]
    #[command(group(ArgGroup::new("source").required(true).args(["instance", "live"])))]
    Test {
        #[arg(help = "The environment")]
        environment: Target,
        #[arg(requires = "database", help = "The PostgreSQL service the archive came from")]
        instance: Option<Name>,
        #[arg(help = "The database the archive holds")]
        database: Option<String>,
        #[arg(default_value = "latest", help = "Archive UUID, or latest for the newest retained archive of this database")]
        archive: ArchiveId,
        #[arg(long, value_name = "APP.REQUEST", help = "Capture this live database request instead of reading an archive")]
        live: Option<String>,
        #[arg(long, conflicts_with = "live", help = "Use a named machine's Docker engine instead of the local engine")]
        machine: Option<Name>,
        #[arg(long, help = "Print the report as JSON")]
        json: bool,
    },
}

// --- [TELEMETRY]

#[derive(Debug, Args)]
pub(crate) struct History {
    #[arg(long = "history", env = observation::HISTORY, help = "SQLite observation database. Defaults to the engine's user store")]
    pub(crate) file: Option<PathBuf>,
    #[arg(long, help = "Keep observations received within this period")]
    pub(crate) retain_for: Option<Duration>,
    #[arg(long, help = "Maximum retained batches")]
    pub(crate) retain_batches: Option<NonZero<u32>>,
    #[arg(long, help = "Maximum retained OTLP payload bytes")]
    pub(crate) retain_bytes: Option<Size>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum Telemetry {
    #[command(about = "Read retained OpenTelemetry evidence or project a service or error report")]
    Query {
        #[arg(default_value_t, value_parser = query_kind(), help = "Kind of record")]
        kind: QueryKind,
        #[command(flatten)]
        search: Search,
        #[arg(long, requires = "deployment", conflicts_with = "before", help = "Compare route timings with this deployment ID")]
        baseline: Option<String>,
    },
    #[command(about = "Probe an HTTP endpoint from this machine and retain the result")]
    Probe {
        #[command(flatten)]
        history: History,
        #[command(flatten)]
        identity: ProbeArguments,
        endpoint: Url,
        #[arg(long, help = "HTTP method. Defaults to GET")]
        method: Option<Method>,
        #[arg(long = "header", value_name = "NAME:VALUE", help = "Send an HTTP request header. Repeat for multiple headers")]
        headers: Vec<HeaderArgument>,
        #[arg(long, help = "Maximum time for one request")]
        timeout: Option<Duration>,
        #[arg(long, help = "First accepted status")]
        expect_from: Option<StatusCode>,
        #[arg(long, help = "Last accepted status")]
        expect_to: Option<StatusCode>,
        #[arg(long, help = "Continue probing on the stated cadence")]
        watch: bool,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Evaluate a service level objective against stored independent probes")]
    #[command(group(ArgGroup::new("alert_rule").args(["budget", "rules"])))]
    Slo {
        #[command(flatten)]
        history: History,
        #[command(flatten)]
        identity: ProbeArguments,
        #[arg(long, help = "Target availability as a fraction between zero and one")]
        target: f64,
        #[arg(long, default_value = "7d")]
        window: Duration,
        #[arg(long)]
        until: Option<Moment>,
        #[command(flatten)]
        alert: Alert,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Serve the dashboard, Prometheus metrics and OpenTelemetry receiver")]
    Serve {
        #[command(flatten)]
        history: History,
        #[arg(long, default_value = "127.0.0.1:4318")]
        bind: SocketAddr,
        #[arg(long, default_value = "4MiB", value_parser = body_size, help = "Maximum encoded and decoded OTLP body size")]
        request_bytes: NonZero<u32>,
        #[arg(long, default_value = "8", help = "Maximum concurrent ingestion and query requests")]
        in_flight: NonZero<u16>,
        #[arg(long, default_value = "10s", help = "Time for one exporter to send its request body")]
        request_timeout: Duration,
        #[arg(long, help = "Print the dashboard's bound HTTP address as JSON")]
        json: bool,
    },
    #[command(about = "Import recorded release operations from a named environment into observation history")]
    Releases {
        #[command(flatten)]
        report: NamedReport,
        #[command(flatten)]
        history: History,
        #[arg(long, help = "Also export release signals using OpenTelemetry collector settings")]
        otlp: bool,
    },
}

#[derive(Debug, Args)]
pub(crate) struct Search {
    #[arg(long, env = observation::HISTORY, help = "SQLite observation database. Defaults to the engine's user store")]
    pub(crate) history: Option<PathBuf>,
    #[arg(long, allow_negative_numbers = true, help = "First timestamp to include in RFC 3339 or Unix seconds. Defaults to one hour before --until")]
    pub(crate) since: Option<Moment>,
    #[arg(long, allow_negative_numbers = true, help = "Last timestamp to include in RFC 3339 or Unix seconds. Defaults to the current time")]
    pub(crate) until: Option<Moment>,
    #[arg(long, help = "OpenTelemetry service namespace")]
    pub(crate) namespace: Option<String>,
    #[arg(long, help = "OpenTelemetry deployment environment")]
    pub(crate) environment: Option<String>,
    #[arg(long)]
    pub(crate) service: Option<String>,
    #[arg(long)]
    pub(crate) host: Option<String>,
    #[arg(long, help = "OpenTelemetry deployment ID")]
    pub(crate) deployment: Option<String>,
    #[arg(long, help = "OpenTelemetry trace ID, 32 hexadecimal characters")]
    pub(crate) trace: Option<String>,
    #[arg(long, help = "Continue at the returned cursor for an earlier batch")]
    pub(crate) before: Option<i64>,
    #[arg(long, help = "Maximum raw batches or errors. Defaults to 100")]
    pub(crate) limit: Option<NonZero<u32>>,
    #[arg(long, help = "Print a compact JSON report")]
    pub(crate) json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct Alert {
    #[arg(long = "alert", help = "Alert rule: budget:short-window:long-window. Repeat for multiple windows")]
    pub(crate) rules: Vec<AlertArgument>,
    #[arg(long, requires_all = ["short_window", "long_window"], help = "Fraction of the error budget consumed within the long window that triggers an alert")]
    pub(crate) budget: Option<f64>,
    #[arg(long, requires = "budget")]
    pub(crate) short_window: Option<Duration>,
    #[arg(long, requires = "budget")]
    pub(crate) long_window: Option<Duration>,
    #[arg(long, requires = "alert_rule", help = "POST firing and recovery transitions to this URL")]
    pub(crate) webhook: Option<Url>,
    #[arg(long, default_value = "10s")]
    pub(crate) webhook_timeout: Duration,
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

fn query_kind() -> ValueParser { ValueParser::new(PossibleValuesParser::new(QueryKind::VARIANTS.iter().copied().map(<&str>::from)).try_map(|word| word.parse::<QueryKind>())) }

fn body_size(text: &str) -> Result<NonZero<u32>, Box<dyn core::error::Error + Send + Sync>> {
    let Size(bytes) = text.parse()?;
    Ok(NonZero::<u32>::try_from(bytes)?)
}
