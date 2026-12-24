use std::ffi::OsString;

use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer};
use zirbana::reference::{Address, Id, Kind, LOCAL};

use super::Moment;
use crate::plan::Target;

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
    #[serde(default, deserialize_with = "words")]
    pub command: Vec<OsString>,
    #[arg(skip)]
    #[schemars(description = "Text sent to the command's standard input")]
    pub stdin: Option<String>,
}

impl Connect {
    pub const NAME: &'static str = "connect";
    pub const ABOUT: &'static str = "Open a machine shell, a service client, or a command inside a deployed container";
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Exec {
    #[arg(help = "The app whose values the command receives, such as app:shop")]
    pub app: Id<{ Kind::App }>,
    #[arg(last = true, required = true, help = "The command and its arguments, after `--`")]
    #[schemars(with = "Vec<String>", length(min = 1), description = "The command and its arguments")]
    #[serde(deserialize_with = "command")]
    pub command: Vec<OsString>,
    #[arg(skip)]
    #[schemars(description = "Text sent to the command's standard input")]
    pub stdin: Option<String>,
}

impl Exec {
    pub const NAME: &'static str = "exec";
    pub const ABOUT: &'static str = "Run a local command with the app's settings and service connections";
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Logs {
    #[arg(help = "Address of an app, process, resource or container, such as app:shop/process:web. Prefix it with machine:<name>/ to select a host")]
    pub name: Address,
    #[arg(default_value = LOCAL, help = "The environment")]
    #[serde(default)]
    pub environment: Target,
    #[arg(long, short, help = "Continue until the container stops or you interrupt the command")]
    #[serde(skip)]
    pub follow: bool,
    #[arg(long, help = "Show only the last N lines of each container before following")]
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
    pub const NAME: &'static str = "logs";
    pub const ABOUT: &'static str = "Read the standard output and errors of every container of an app, process or service";
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn words<'de, D: Deserializer<'de>>(reader: D) -> Result<Vec<OsString>, D::Error> { Ok(Vec::<String>::deserialize(reader)?.into_iter().map(OsString::from).collect()) }

fn command<'de, D: Deserializer<'de>>(reader: D) -> Result<Vec<OsString>, D::Error> { Ok(NEVec::<String>::deserialize(reader)?.into_iter().map(OsString::from).collect()) }
