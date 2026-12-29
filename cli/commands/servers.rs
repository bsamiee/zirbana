use core::{net::SocketAddr, num::NonZero};
use std::{env, process::ExitCode};

use clap::Args;
use futures::{FutureExt, future::BoxFuture};
use jiff::Timestamp;
use tokio::{net::TcpListener, signal::unix::SignalKind};
use zirbana::quantities::{Duration, Size};
use zirbana_deployment::{DeploymentError, requests::telemetry::History};
use zirbana_mcp::Server;
use zirbana_service_manager::supervision::Stop;
use zirbana_telemetry::{OtlpExporter, OtlpReceiver, TelemetryStore, export::Destinations, receive::Limits};
use zirbana_terminal::{program::Runtime, signals::wait_for_signal};

use super::blocked;
use crate::arguments::{OutputFormat, ProjectOptions};
use crate::errors::CliError;
use crate::output::Output;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, serde::Serialize, derive_more::Display)]
#[display("Telemetry dashboard at http://{http}\n")]
struct Dashboard {
    http: SocketAddr,
}

#[derive(Debug, Args)]
pub(crate) struct TelemetryServer {
    #[command(flatten)]
    history: History,
    #[arg(long, default_value = "127.0.0.1:4318")]
    bind: SocketAddr,
    #[arg(long, default_value_t = Limits::default().body_bytes, value_parser = parse_body_size, help = "Maximum encoded and decoded OTLP body size")]
    request_bytes: NonZero<u32>,
    #[arg(long, default_value_t = Limits::default().requests, help = "Maximum concurrent exports and, separately, maximum concurrent queries")]
    in_flight: NonZero<u16>,
    #[arg(long, help = "Time one export or query may take, its wait included")]
    request_timeout: Option<Duration>,
    #[arg(long, value_name = "DESTINATION", help = "Forward received telemetry to the collector configured by OTEL_EXPORTER_OTLP_* and retry pending exports for this destination")]
    otlp: Option<String>,
    #[command(flatten)]
    format: OutputFormat,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn mcp(project: &ProjectOptions) -> Result<ExitCode, CliError> { run_server(async |stopped| Ok(Box::pin(Server::new(project.host().await?, project.within).serve_stdio(stopped)).await?)) }

pub(crate) fn telemetry(
    project: &ProjectOptions,
    _: &Output,
    TelemetryServer { history, bind, request_bytes, in_flight, request_timeout, otlp, format }: TelemetryServer,
) -> Result<ExitCode, CliError> {
    run_server(async |stopped| {
        let store = TelemetryStore::new(&history.path(&project.host().await?));
        let listening = CliError::during("listen for telemetry");
        let listener = TcpListener::bind(bind).await.map_err(listening)?;
        let defaults = Limits::default();
        let limits = Limits { body_bytes: request_bytes, requests: in_flight, timeout: request_timeout.map_or(defaults.timeout, Into::into), ..defaults };
        let collector = otlp.map(|destination| OtlpExporter::new(&Destinations::default(), env::vars_os()).map(|exporter| (destination, exporter))).transpose().map_err(DeploymentError::from)?;
        store.expire(Timestamp::now()).await.map_err(DeploymentError::from)?;
        let dashboard = Dashboard { http: listener.local_addr().map_err(listening)? };
        format.print(&dashboard, || serde_json::to_string(&dashboard))?;
        OtlpReceiver::new(store, limits, collector).serve(listener, stopped).await.map_err(CliError::during("serve the telemetry receiver"))
    })
}

fn run_server(work: impl AsyncFnOnce(BoxFuture<'static, ()>) -> Result<(), CliError>) -> Result<ExitCode, CliError> {
    blocked(Runtime::Pool { shutdown: <Stop>::GRACE }, async {
        let stopped = wait_for_signal([SignalKind::interrupt(), SignalKind::terminate()])?;
        work(stopped.map(drop).boxed()).await.map(|()| ExitCode::SUCCESS)
    })
}

fn parse_body_size(text: &str) -> Result<NonZero<u32>, Box<dyn core::error::Error + Send + Sync>> {
    let Size(bytes) = text.parse()?;
    Ok(NonZero::<u32>::try_from(bytes)?)
}
