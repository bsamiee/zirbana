use std::ffi::OsString;
use std::process::{self, Termination};

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer};
use zirbana_deployment::access::{self, Address, LogOptions};
use zirbana_document::names::Name;

use crate::error::CliError;
use crate::invocation::EnvironmentSelection;
use crate::project::Project;

#[derive(Debug, clap::Subcommand, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub(crate) enum Access {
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
    Logs {
        #[arg(help = "App.process, app.request, or container name, optionally prefixed with machine/")]
        name: Address,
        #[command(flatten)]
        environment: EnvironmentSelection,
        #[arg(long, short, help = "Continue until the container stops or you interrupt the command")]
        follow: bool,
        #[arg(long, help = "Show only the last N lines before following")]
        tail: Option<usize>,
        #[arg(long, help = "Include the recorded timestamp of each line")]
        timestamps: bool,
        #[arg(long, allow_negative_numbers = true, help = "First timestamp to include, in RFC 3339 or Unix seconds")]
        since: Option<LogTime>,
        #[arg(long, allow_negative_numbers = true, help = "Stop at this timestamp, in RFC 3339 or Unix seconds")]
        until: Option<LogTime>,
    },
    #[command(about = "Run a local command with the app's settings and service connections")]
    Exec {
        #[arg(help = "The app whose values the command receives")]
        app: Name,
        #[arg(last = true, required = true, help = "The command and its arguments, after `--`")]
        command: Vec<OsString>,
    },
}

impl Access {
    pub(crate) fn run(self, project: &Project) -> Result<process::ExitCode, CliError> {
        let invocation = <&'static str>::from(&self);
        match self {
            Self::Connect { name, environment: EnvironmentSelection { environment }, command } =>
                project.run(invocation, async |run, _, declaration, host| Ok(access::connect(run, declaration, &environment, host, &name, &command).await?)),
            Self::Logs { name, environment: EnvironmentSelection { environment }, follow, tail, timestamps, since, until } => project
                .run(invocation, async |run, _, declaration, host| {
                    let options = LogOptions { follow, tail, timestamps, since: since.map(LogTime::get), until: until.map(LogTime::get) };
                    Ok(access::logs(run, declaration, &environment, host, &name, options, (tokio::io::stdout(), tokio::io::stderr())).await?)
                })
                .map(Termination::report),
            Self::Exec { app, command } => project.run(invocation, async |run, _, declaration, host| Ok(access::command::execute(run, declaration, &app, &command, host).await?)),
        }
    }
}

#[derive(Debug, Clone, Copy, JsonSchema)]
#[schemars(with = "String", description = "An RFC 3339 timestamp or Unix seconds")]
pub(crate) struct LogTime(Timestamp);

impl LogTime {
    pub(crate) const fn get(self) -> Timestamp { self.0 }
}

impl core::str::FromStr for LogTime {
    type Err = jiff::Error;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text.parse::<i64>() {
            Ok(seconds) => Timestamp::from_second(seconds),
            Err(_) => text.parse(),
        }
        .map(Self)
    }
}

impl<'de> Deserialize<'de> for LogTime {
    fn deserialize<D: Deserializer<'de>>(reader: D) -> Result<Self, D::Error> { String::deserialize(reader)?.parse().map_err(serde::de::Error::custom) }
}
