use core::fmt;
use std::collections::BTreeMap;

use bollard_stubs::models::ContainerSummaryStateEnum;
use serde::Serialize;
use thiserror::Error;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub project: String,
    pub containers: BTreeMap<String, ContainerObservation>,
    pub failures: Vec<SampleFailure>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ContainerObservation {
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub postgres: Option<Box<Postgres>>,
    #[serde(flatten)]
    pub status: Observation,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Observation {
    Sampled { metrics: Box<Measurements> },
    Unavailable { state: ContainerSummaryStateEnum },
    Failed { error: String },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Error)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum SampleFailure {
    #[error("Docker omitted the container ID for {name}")]
    ContainerId { name: String },
    #[error("Docker start time for {container}: {error}")]
    ContainerStart { container: String, error: String },
    #[error("PostgreSQL {container}: {error}")]
    Postgres { container: String, error: String },
}

#[derive(Debug, Error)]
pub enum MetricsError {
    #[error("list containers for project {project}: {source}")]
    List { project: String, source: bollard::errors::Error },
    #[error("Docker returned no current container sample")]
    NoSample,
    #[error("Docker returned invalid sample time: {0}")]
    Time(#[from] jiff::Error),
    #[error("Container metrics are unavailable for Docker platform {0}")]
    Platform(String),
    #[error("Unsupported OTLP metrics protocol {0}; expected http/protobuf")]
    Protocol(String),
    #[error("Invalid OTLP metrics endpoint")]
    Endpoint,
    #[error("Invalid OTLP metrics endpoint: {0}")]
    Url(#[from] url::ParseError),
    #[error("Invalid OTLP metrics timeout in milliseconds: {0}")]
    Timeout(#[from] core::num::ParseIntError),
    #[error("Invalid OTLP metrics headers")]
    Headers,
    #[error("Export OTLP metrics: {0}")]
    Export(#[from] reqwest::Error),
    #[error("Decode OTLP metrics response: {0}")]
    Response(#[from] prost::DecodeError),
    #[error("OTLP receiver reported {points} rejected data points: {message}")]
    Rejected { points: i64, message: String },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Snapshot {
    #[must_use]
    pub fn has_failures(&self) -> bool { !self.failures.is_empty() || self.containers.values().any(|observation| matches!(observation.status, Observation::Failed { .. })) }
}

impl fmt::Display for Snapshot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(formatter, "Project {} · {} containers", self.project, self.containers.len())?;
        self.containers.iter().try_for_each(|(id, observation)| {
            match observation.name.as_deref() {
                Some(name) => writeln!(formatter, "{name} ({id})"),
                None => writeln!(formatter, "{id}"),
            }?;
            if let Some(server) = &observation.postgres {
                write!(formatter, "{server}")?;
            }
            match &observation.status {
                Observation::Sampled { metrics } => write!(formatter, "{metrics}"),
                Observation::Unavailable { state } => writeln!(formatter, "  Metrics unavailable ({state})"),
                Observation::Failed { error } => writeln!(formatter, "  Metrics failed: {error}"),
            }
        })?;
        self.failures.iter().try_for_each(|error| writeln!(formatter, "  {error}"))
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod export;
mod postgres;
mod sample;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use export::{ExportOptions, export};
pub use postgres::{LockStatistics, LockWait, Postgres};
pub use sample::{BlockIo, Cpu, DeviceIo, Measurements, Memory, NetworkIo, Traffic, observe};
