use std::io::{self, Write};
use std::process::ExitCode;

use futures::FutureExt;
use jiff::Timestamp;
use tokio::net::TcpListener;
use tokio::signal::unix::SignalKind;
use zirbana::app::process::Stop;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::observation::history_path;
use zirbana_mcp::Server;
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::{OtlpReceiver, TelemetryStore};
use zirbana_terminal::process::wait_for_signal;
use zirbana_terminal::program::Runtime;

use crate::arguments::{Project, Serve};
use crate::errors::{Action, CliError};
use crate::output::{Output, print};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn mcp(project: Project) -> Result<ExitCode, CliError> {
    let within = project.within;
    let host = project.host()?;
    serving(async {
        let stopped = wait_for_signal([SignalKind::interrupt(), SignalKind::terminate()])?;
        Ok(Box::pin(Server::new(host, within).serve_stdio(stopped.map(|_| ()))).await?)
    })
}

pub(super) fn telemetry(project: Project, Serve { history, bind, request_bytes, in_flight, request_timeout, format }: Serve) -> Result<ExitCode, CliError> {
    let host = project.host()?;
    serving(async {
        let stopped = wait_for_signal([SignalKind::interrupt(), SignalKind::terminate()])?;
        let store = TelemetryStore::new(&history_path(&host, history));
        store.expire(Timestamp::now()).await.map_err(DeploymentError::from)?;
        let listening = |source| CliError::Io { action: Action::Listen, source };
        let listener = TcpListener::bind(bind).await.map_err(listening)?;
        let address = listener.local_addr().map_err(listening)?;
        match format.into() {
            Output::Json => print(format!("{}\n", serde_json::json!({ "http": address })).as_bytes())?,
            Output::Text => writeln!(io::stderr(), "Observation dashboard at http://{address}").map_err(listening)?,
        }
        let limits = Limits { body_bytes: request_bytes, requests: in_flight, timeout: request_timeout.map_or_else(|| Limits::default().timeout, Into::into) };
        OtlpReceiver::new(store, limits).serve(listener, stopped.map(|_| ())).await.map_err(|source| CliError::Io { action: Action::Serve, source })
    })
}

fn serving(work: impl Future<Output = Result<(), CliError>>) -> Result<ExitCode, CliError> {
    Runtime::Pool { shutdown: Stop::within().into() }.block_on(work).map_err(|source| CliError::Io { action: Action::Runtime, source })?.map(|()| ExitCode::SUCCESS)
}
