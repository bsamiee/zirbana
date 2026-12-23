use futures::FutureExt;
use tokio::signal::unix::SignalKind;
use tokio::task::LocalSet;
use zirbana::app::process::Stop;
use zirbana_mcp::Server;
use zirbana_terminal::process::wait_for_signal;
use zirbana_terminal::program::Runtime;

use crate::arguments::Project;
use crate::errors::{Action, CliError};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn serve(project: Project) -> Result<(), CliError> {
    let within = project.within;
    let host = project.host()?;
    let serving = async {
        let stopped = wait_for_signal([SignalKind::interrupt(), SignalKind::terminate()])?;
        Ok(Server::new(host, within).serve_stdio(stopped.map(|_| ())).await?)
    };
    Runtime::Pool { shutdown: Stop::within().into() }.block_on(LocalSet::new().run_until(serving)).map_err(|source| CliError::Io { action: Action::Runtime, source })?
}
