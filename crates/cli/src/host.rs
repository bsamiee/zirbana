use core::num::NonZero;
use std::ffi::OsString;
use std::io::{self, ErrorKind, Write as _};
use std::path::PathBuf;
use std::thread;

use clap::ArgAction;
use clap::builder::{BoolValueParser, PathBufValueParser, TypedValueParser as _, ValueParser};
use secrecy::SecretString;
use tokio::runtime::{Builder, Runtime};
use zirbana_document::{Os, Scope};

use crate::error::{EngineError, Operation, Printed, Program};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const SYSTEM: Os = cfg_select! {
    target_os = "macos" => Os::Macos,
    _ => Os::Linux,
};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, clap::Args)]
#[command(about = "The home whose `.zirbana` folder is the engine's folder of user scope, its spelling's `//`, `.`, and trailing \
    `/` dropped, so one folder takes one name of its timer", long_about = None)]
pub(crate) struct Home {
    #[arg(long, env = "HOME", hide = true, value_parser = normal())]
    pub(crate) home: PathBuf,
}

#[derive(Debug, clap::Args)]
#[command(about = "What a command reads of this computer: its user's home, the `PATH` the engine's helpers run under, and each credential \
    its environment holds under the variable its vendor reads", long_about = None)]
pub(crate) struct Host {
    #[command(flatten)]
    pub(crate) home: Home,
    #[arg(long, env = "PATH", hide = true)]
    pub(crate) path: OsString,
    #[arg(help = "The credentials of the registries that sign a pull, in Docker's own form, from `DOCKER_AUTH_CONFIG` alone", long_help = None)]
    #[arg(long, env = zirbana_document::DOCKER_AUTH_CONFIG, hide = true)]
    pub(crate) auth_config: Option<SecretString>,
    #[arg(help = "The token a named environment's secrets are read from Doppler with, from `DOPPLER_TOKEN` alone", long_help = None)]
    #[arg(long, env = zirbana_document::doppler::TOKEN, hide = true)]
    pub(crate) doppler_token: Option<SecretString>,
    #[arg(help = "The state bucket's Cloudflare API token, from `CLOUDFLARE_API_TOKEN` alone, outside the secret store", long_help = None)]
    #[arg(long, env = zirbana_document::cloudflare::TOKEN, hide = true)]
    pub(crate) cloudflare_token: Option<SecretString>,
}

#[derive(Debug, clap::Args)]
#[command(about = "The scope a command acts in: the user's unless `--system` states the system's", long_about = None)]
pub(crate) struct Scoped {
    #[arg(help = "Acts in system scope in place of user scope, as a machine's timer and a daemon of system scope run as root", long_help = None)]
    #[arg(id = "system", long = "system", action = ArgAction::SetTrue, value_parser = ValueParser::new(BoolValueParser::new().map(|system| if system { Scope::System } else { Scope::User })))]
    pub(crate) scope: Scope,
}

#[derive(Debug, clap::Args)]
#[command(about = "The engine's folder one sweep reads: the user's under its home, or the system's, `/var/lib/zirbana`, which names no home", long_about = None)]
pub(crate) struct Swept {
    #[command(flatten)]
    pub(crate) scoped: Scoped,
    #[arg(help = "The home of user scope, which `--system` reads none of", long_help = None)]
    #[arg(long, env = "HOME", hide = true, value_parser = normal(), required_unless_present = "system")]
    pub(crate) home: Option<PathBuf>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn normal() -> ValueParser { ValueParser::new(PathBufValueParser::new().map(|path: PathBuf| path.components().collect::<PathBuf>())) }

pub(crate) fn runtime() -> Result<Runtime, EngineError> {
    Builder::new_current_thread().enable_all().build().map_err(|source| EngineError::Io { operation: Operation::Start(Program::Runtime), source })
}

pub(crate) fn processors() -> Result<NonZero<usize>, EngineError> { thread::available_parallelism().map_err(|source| EngineError::Io { operation: Operation::Count, source }) }

pub(crate) fn unread(written: io::Result<()>) -> io::Result<()> { written.or_else(|source| (source.kind() == ErrorKind::BrokenPipe).ok_or(source)) }

pub(crate) fn printed(what: Printed, bytes: &[u8]) -> Result<(), EngineError> {
    let mut stdout = io::stdout().lock();
    unread(try {
        stdout.write_all(bytes)?;
        stdout.flush()?
    })
    .map_err(|source| EngineError::Io { operation: Operation::Print(what), source })
}
