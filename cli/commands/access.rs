use std::ffi::OsString;
use std::process::ExitCode;

use zirbana::names::Name;
use zirbana_deployment::access::{self, Address, LogOptions};
use zirbana_deployment::plan::Target;

use crate::arguments::{EnvironmentSelection, Logs, Project};
use crate::errors::CliError;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn connect(project: Project, name: &Address, environment: &Target, command: &[OsString]) -> Result<ExitCode, CliError> {
    project.run("connect", async |run, document, host| access::connect(run, document, environment, host, name, command).await).map(Into::into)
}

pub(super) fn exec(project: Project, app: &Name, command: &[OsString]) -> Result<ExitCode, CliError> {
    project.run("exec", async |run, document, host| access::command::execute(run, document, app, command, host).await).map(Into::into)
}

pub(super) fn logs(project: Project, Logs { name, environment: EnvironmentSelection { environment }, follow, tail, timestamps, since, until }: Logs) -> Result<(), CliError> {
    let options = LogOptions { follow, tail, timestamps, since: since.map(|moment| moment.0), until: until.map(|moment| moment.0) };
    project.run("logs", async |run, document, host| access::logs(run, document, &environment, host, &name, options, (tokio::io::stdout(), tokio::io::stderr())).await)
}
