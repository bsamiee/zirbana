use std::ffi::OsString;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_with::{As, FromInto};
use zirbana::reference::{Address, LOCAL};
use zirbana_terminal::process;

use super::{Answered, Moment, Operation, Process, Reply, Streams, defined, operations};
use crate::DeploymentError;
use crate::definition::target::Target;
use crate::development::command::Program;
use crate::host::{Host, Run};

// --- [MODULES] -------------------------------------------------------------------------

mod connect;
mod containers;
mod logs;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Connect {
    #[arg(help = "Address of a machine, process, resource or container, such as app:shop/database:db. Prefix it with machine:<name>/ or cluster:<name>/ to select a host")]
    pub name: Address,
    #[arg(default_value = LOCAL, help = "The environment")]
    #[serde(default)]
    pub environment: Target,
    #[arg(last = true, help = "Run this command and its arguments after `--`")]
    #[schemars(with = "Vec<String>", description = "The command and its arguments. Defaults to the target's shell or client")]
    #[serde(default, deserialize_with = "As::<Vec<FromInto<String>>>::deserialize")]
    pub command: Vec<OsString>,
    #[arg(skip)]
    #[schemars(description = "Text sent to the command's standard input")]
    pub stdin: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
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
    type Answer<'answer> = Process;

    async fn answer(self, run: &Run, host: &Host, mut reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { program, command, stdin } = &self;
        let streams = match reply.streams() {
            None => process::Streams::Inherited,
            Some(Streams { stdout, stderr }) => process::Streams::Copied { input: stdin.as_deref().map(str::as_bytes), stdout, stderr },
        };
        let executing = defined(run, host, None, async |run, definition| {
            let bound = run.bounded(async || definition.bound(host).await).await?;
            program.exec(run, bound.as_ref().unwrap_or(definition), host, command, streams).await
        });
        reply.send(&executing.await?)
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Logs {
    #[arg(help = "Address of an app, process, resource or container, such as app:shop/process:web. Prefix it with machine:<name>/ or cluster:<name>/ to select a host")]
    pub name: Address,
    #[arg(default_value = LOCAL, help = "The environment")]
    #[serde(default)]
    pub environment: Target,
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
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    connect: Run Connect, "Open a machine shell, a service client, or a command inside a deployed container";
    exec: Run Exec, "Run a local command with the app's settings and service connections";
    logs: Read Logs, "Read the standard output and errors of every container of an app, process or service";
}
