use core::net::SocketAddr;
use std::env;
use std::process::ExitCode;

use futures::FutureExt;
use futures::future::BoxFuture;
use jiff::Timestamp;
use tokio::net::TcpListener;
use tokio::signal::unix::SignalKind;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::requests::Reply;
use zirbana_mcp::Server;
use zirbana_service_manager::supervision::Stop;
use zirbana_telemetry::export::Destinations;
use zirbana_telemetry::receive::Limits;
use zirbana_telemetry::{OtlpExporter, OtlpReceiver, TelemetryStore};
use zirbana_terminal::process::wait_for_signal;
use zirbana_terminal::program::Runtime;

use super::blocked;
use crate::arguments::{Project, Serve};
use crate::errors::CliError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, serde::Serialize, derive_more::Display)]
#[display("Observation dashboard at http://{http}\n")]
struct Dashboard {
    http: SocketAddr,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn mcp(project: Project) -> Result<ExitCode, CliError> {
    let within = project.within;
    let host = project.host()?;
    serving(async |stopped| Ok(Box::pin(Server::new(host, within).serve_stdio(stopped)).await?))
}

pub(crate) fn telemetry(project: Project, Serve { history, bind, request_bytes, in_flight, request_timeout, otlp, mut output }: Serve) -> Result<ExitCode, CliError> {
    let host = project.host()?;
    serving(async |stopped| {
        let store = TelemetryStore::new(&history.path(&host));
        store.expire(Timestamp::now()).await.map_err(DeploymentError::from)?;
        let listening = CliError::during("listen for telemetry");
        let listener = TcpListener::bind(bind).await.map_err(listening)?;
        let address = listener.local_addr().map_err(listening)?;
        output.send(&Dashboard { http: address })?;
        let limits = Limits { body_bytes: request_bytes, requests: in_flight, timeout: request_timeout.map_or_else(|| Limits::default().timeout, Into::into), ..Limits::default() };
        let collector = otlp.map(|destination| Ok::<_, DeploymentError>((destination, OtlpExporter::new(&Destinations::default(), env::vars_os())?))).transpose()?;
        OtlpReceiver::new(store, limits, collector).serve(listener, stopped).await.map_err(CliError::during("serve the telemetry receiver"))
    })
}

fn serving(work: impl AsyncFnOnce(BoxFuture<'static, ()>) -> Result<(), CliError>) -> Result<ExitCode, CliError> {
    blocked(Runtime::Pool { shutdown: <Stop>::GRACE }, async {
        let stopped = wait_for_signal([SignalKind::interrupt(), SignalKind::terminate()])?;
        work(stopped.map(drop).boxed()).await.map(|()| ExitCode::SUCCESS)
    })
}
