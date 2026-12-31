use core::future::ready;
use std::error::Report;
use std::ffi::OsString;

use futures::StreamExt;
use futures::future::Either;
use serde_with::{As, FromInto};
use zirbana::reference::Address;
use zirbana_docker::containers::logs::{Line, Selection};
use zirbana_docker::output::Stream;
use zirbana_terminal::TerminalError;
use zirbana_terminal::console::Console;
use zirbana_terminal::process::ExitStatus;
use zirbana_terminal::standard_streams::Writer;

use super::{At, Execution, Kind, Moment, Operation, Reply, operations, request};
use crate::access;
use crate::development::command::Program;
use crate::{Cancel, DeploymentError};

// --- [TYPES] ---------------------------------------------------------------------------

#[request(subject, target)]
pub struct Connect {
    #[arg(help = "Address of a machine, process, resource or container, such as app:shop/database:db. Prefix it with machine:<name>/ or cluster:<name>/ to select a host")]
    pub name: Address,
    #[arg(last = true, help = "Run this command and its arguments after `--`")]
    #[schemars(with = "Vec<String>", description = "The command and its arguments. Defaults to the target's shell or client")]
    #[serde(default, deserialize_with = "As::<Vec<FromInto<String>>>::deserialize")]
    pub command: Vec<OsString>,
    #[arg(skip)]
    #[schemars(description = "Text sent to the command's standard input")]
    pub stdin: Option<String>,
}

impl Operation for Connect {
    type Report<'answer> = Execution;
    type Output = Execution;

    const KIND: Kind = Kind::Process;

    async fn perform(self, context: At<'_, Self>, reply: &mut dyn Reply<Self>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        context.connect(&self.name, &self.command, reply.output().map(|console| with_input(console, self.stdin.as_deref()))).await
    }
}

#[request(Target::Local)]
pub struct Exec {
    #[arg(help = "The app whose values the command receives, such as app:shop, or the process it runs in place of, such as app:shop/process:web")]
    pub program: Program,
    #[arg(last = true, required = true, help = "The command and its arguments, after `--`")]
    #[schemars(with = "Vec<String>", length(min = 1), description = "The command and its arguments")]
    #[serde(deserialize_with = "As::<Vec<FromInto<String>>>::deserialize")]
    pub command: Vec<OsString>,
    #[arg(skip)]
    #[schemars(description = "Text sent to the command's standard input")]
    pub stdin: Option<String>,
}

impl Operation for Exec {
    type Report<'answer> = Execution;
    type Output = Execution;

    const KIND: Kind = Kind::Process;

    async fn perform(self, context: At<'_, Self>, reply: &mut dyn Reply<Self>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        context.exec(&self.program, &self.command, reply.output().map(|console| with_input(console, self.stdin.as_deref()))).await
    }
}

#[request(subject, target)]
pub struct Logs {
    #[arg(help = "Address of an app, process, resource or container, such as app:shop/process:web. Prefix it with machine:<name>/ or cluster:<name>/ to select a host")]
    pub name: Address,
    #[arg(long, short, help = "Continue through restarts until each container is stopped or removed, or you interrupt the command")]
    #[serde(skip)]
    pub follow: bool,
    #[arg(long, value_name = "N", help = "Show only the last N lines of each container before following")]
    #[schemars(description = "Show only the last lines of each container, or every line with null")]
    #[serde(default = "Logs::recent")]
    pub tail: Option<usize>,
    #[arg(long, help = "Include the recorded timestamp of each line")]
    #[serde(default)]
    pub timestamps: bool,
    #[arg(long, allow_negative_numbers = true, help = "First timestamp to include, in RFC 3339 or Unix seconds")]
    pub since: Option<Moment>,
    #[arg(long, allow_negative_numbers = true, help = "Stop at this timestamp, in RFC 3339 or Unix seconds")]
    pub until: Option<Moment>,
}

impl Logs {
    #[expect(clippy::unnecessary_wraps, reason = "The default of a field that can also hold no limit")]
    const fn recent() -> Option<usize> { Some(100) }

    async fn print(&self, access::Logs { containers, lines }: access::Logs, mut console: Console<'_>) -> Result<(), DeploymentError> {
        let is_named = containers.len() > 1;
        let mut failures = Vec::new();
        let texts = lines.filter_map(|line| {
            ready(match line {
                Ok((address, Line { at, stream, bytes })) => {
                    let name = if is_named { format!("{address} ") } else { String::new() };
                    let time = if self.timestamps { format!("{at:.9} ") } else { String::new() };
                    let ending = if is_named && !bytes.ends_with(b"\n") { "\n" } else { "" };
                    let text = [name.as_bytes(), time.as_bytes(), &bytes, ending.as_bytes()].concat();
                    Some(Ok(match stream {
                        Stream::Stdout => Either::Left(text),
                        Stream::Stderr => Either::Right(text),
                    }))
                }
                Err(error) => {
                    if self.follow {
                        tracing::warn!(error = %Report::new(&error), "stopped reading");
                    }
                    failures.push(error);
                    None
                }
            })
        });
        let printed = console.relay::<_, DeploymentError>(texts).await;
        DeploymentError::all(failures.into_iter().chain(printed.err()))
    }
}

impl Operation for Logs {
    type Report<'answer> = Execution;
    type Output = Execution;

    const KIND: Kind = Kind::Process;

    async fn perform(self, context: At<'_, Self>, reply: &mut dyn Reply<Self>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        let selection = Selection { since: self.since.map(|Moment(at)| at), until: self.until.map(|Moment(at)| at), tail: self.tail, follow: self.follow };
        let (logs, run) = (context.logs(&self.name, selection).await?, context.run);
        let console = reply.output().map_or_else(|| Ok::<_, TerminalError>(Console::new(Writer::stdout()?, Writer::stderr()?)), Ok)?;
        let printing = async || self.print(logs, console).await;
        let printed = if self.follow { run.serve(printing).await } else { run.bounded(printing).await };
        DeploymentError::interrupted(printed.map(|()| ExitStatus::Exited(0)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn with_input<'run>(console: Console<'run>, stdin: Option<&'run str>) -> Console<'run> { stdin.map(str::as_bytes).into_iter().fold(console, Console::with_input) }

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    connect: Run Connect, "Open a machine shell, a service client, or a command inside a deployed container";
    exec: Run Exec, "Run a local command with the app's settings and service connections";
    logs: Read Logs, "Read the standard output and errors of every container of an app, process or service";
}
