use std::ffi::OsString;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_with::{As, FromInto};
use zirbana::reference::{Address, LOCAL};
use zirbana_terminal::process::ExitStatus;

use super::{Command, Moment, Streams, defined};
use crate::definition::target::Target;
use crate::host::{Host, Run};
use crate::{Cancel, DeploymentError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Connect {
    #[arg(help = "Address of a machine, process, resource or container, such as app:shop/database:db. Prefix it with machine:<name>/ to select a host")]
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

#[async_trait(?Send)]
impl Command for Exec {
    async fn execute(self, run: &Run, host: &Host, streams: Option<Streams<'_>>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        let Self { program, command, stdin } = &self;
        defined(run, host, async |run, definition| program.exec(run, definition, host, (command, stdin.as_deref()), streams).await).await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Logs {
    #[arg(help = "Address of an app, process, resource or container, such as app:shop/process:web. Prefix it with machine:<name>/ to select a host")]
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

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::development::access::Program;
