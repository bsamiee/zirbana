use core::num::NonZero;
use std::ffi::OsString;

use serde_with::{As, FromInto};
use uuid::Uuid;
use zirbana::reference::{Address, Id, Kind};
use zirbana_docker::containers::logs::Selection;

use super::{Execution, Moment, operations};
use crate::development::command::Program;

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    connect: Run Connect(subject, target) {
        #[arg(help = "Address of a machine, process, resource or container, such as app:shop/database:db. Prefix it with machine:<name>/ or cluster:<name>/ to select a host")]
        name: Address,
        #[arg(last = true, help = "Run this command and its arguments after `--`")]
        #[schemars(with = "Vec<String>", description = "The command and its arguments. Defaults to the target's shell or client")]
        #[serde(deserialize_with = "As::<Vec<FromInto<String>>>::deserialize")]
        command: Vec<OsString>,
        #[arg(skip)]
        #[schemars(description = "Text sent to the command's standard input")]
        stdin: Option<String>,
    } = |context, reply| context.connect(&name, &command, reply.output(stdin.as_deref())) => Execution as Process,
        "Open a machine shell, a service client, or a command inside a deployed container";

    exec: Run Exec(Target::Local) {
        #[arg(help = "The app whose values the command receives, such as app:shop, or the process it runs in place of, such as app:shop/process:web")]
        program: Program,
        #[arg(last = true, required = true, help = "The command and its arguments, after `--`")]
        #[schemars(with = "Vec<String>", length(min = 1), description = "The command and its arguments")]
        #[serde(deserialize_with = "As::<Vec<FromInto<String>>>::deserialize")]
        command: Vec<OsString>,
        #[arg(skip)]
        #[schemars(description = "Text sent to the command's standard input")]
        stdin: Option<String>,
    } = |context, reply| context.exec(&program, &command, reply.output(stdin.as_deref())) => Execution as Process, "Run a local command with the app's settings and service connections";

    logs: Read Logs(subject, target) {
        #[arg(help = "Address of an app, process, resource or container, such as app:shop/process:web. Prefix it with machine:<name>/ or cluster:<name>/ to select a host")]
        name: Address,
        #[arg(long, short, help = "Continue through restarts until each container is stopped or removed, or you interrupt the command")]
        #[serde(skip)]
        follow: bool,
        #[arg(long, value_name = "N", help = "Show only the last N lines of each container before following")]
        #[schemars(description = "Show only the last lines of each container, or every line with null", extend("default" = 100))]
        tail: Option<usize>,
        #[arg(long, help = "Include the recorded timestamp of each line")]
        timestamps: bool,
        #[arg(long, allow_negative_numbers = true, help = "First timestamp to include, in RFC 3339 or Unix seconds")]
        since: Option<Moment>,
        #[arg(long, allow_negative_numbers = true, help = "Stop at this timestamp, in RFC 3339 or Unix seconds")]
        until: Option<Moment>,
    } = |context, reply| {
        let selection = Selection { since: since.map(|Moment(at)| at), until: until.map(|Moment(at)| at), tail, follow };
        context.print_logs(&name, selection, timestamps, reply.output(None))
    } => Execution as Process, "Read the standard output and errors of every container of an app, process or service";

    daemon status: Read DaemonStatus(subject, target) {
        #[arg(help = "The daemon's address, such as daemon:sync")]
        name: Id<{ Kind::Daemon }>,
        #[arg(long, help = "Read it on this machine of a named environment alone, such as machine:worker-1")]
        machine: Option<Id<{ Kind::Machine }>>,
    } = |context| context.daemon_status(&name, machine.as_ref()) => DaemonReport, "Read the supervisor's state of an installed daemon";

    daemon restart: Run RestartDaemon(subject, target) {
        #[arg(help = "The daemon's address, such as daemon:sync")]
        name: Id<{ Kind::Daemon }>,
        #[arg(long, help = "Restart it on this machine of a named environment alone, such as machine:worker-1")]
        machine: Option<Id<{ Kind::Machine }>>,
    } = |context| context.restart_daemon(&name, machine.as_ref()) => DaemonReport, "Ask the supervisor to restart an installed daemon";

    workload run: Run StartWorkload(subject, target) {
        #[arg(help = "The address of a manual container, manual app process or scheduled app process")]
        workload: Address,
        #[arg(long, help = "Reuse this UUID for the same workload to retrieve a previous request after a lost reply")]
        id: Option<Uuid>,
    } = |context| context.start_workload(&workload, id.unwrap_or_else(Uuid::now_v7)) => WorkloadRun, "Request an on-demand process or container";

    workload runs: Read WorkloadRuns(subject, target) {
        #[arg(help = "A scheduled or on-demand workload address")]
        workload: Address,
        #[arg(long, default_value = "10", help = "Number of most recent runs")]
        limit: NonZero<usize>,
    } = |context| context.workload_history(workload, limit) => WorkloadHistory, "Read scheduled and requested workload runs";
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::application::daemons::{DaemonInstance, DaemonReport};
pub use crate::application::workloads::WorkloadHistory;
pub use crate::state::invocations::{Skip, Status, Stop, Withdrawal, WorkloadRun};
