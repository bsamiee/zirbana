use core::fmt;
use core::num::NonZero;
use std::error::Report;
use std::sync::Arc;

use bollard::errors::Error;
use serde::{Serialize, Serializer};
use sysexits::ExitCode;
use zirbana_ssh::connection::Connection;

use crate::access::DockerChange;

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum MachineError {
    #[error("`{host}` reported a missing or malformed {field}")]
    Reading {
        host: String,
        field: String,
        #[source]
        source: Option<Box<dyn core::error::Error + Send + Sync>>,
    },
    #[error("`{host}` has no usable Docker inventory of individual GPUs")]
    GpuInventory { host: String },
    #[error("the GPU assignments for container `{container}` are unknown")]
    GpuAssignments { container: String },
    #[error("workload `{workload}` requests {requested} GPUs, with {available} available")]
    GpuCapacity { workload: String, requested: NonZero<u16>, available: usize },
    #[error("`{host}` cannot {operation}")]
    Unavailable {
        host: String,
        operation: String,
        #[source]
        source: Option<Box<dyn core::error::Error + Send + Sync>>,
    },
    #[error("`{host}` timed out during {operation}")]
    Timeout { host: String, operation: &'static str },
    #[error("machine preparation failed while applying {change}{}", completed_summary(completed))]
    Preparation { change: DockerChange, completed: Vec<DockerChange>, source: Box<Self> },
    #[error(transparent)]
    Ssh(#[from] zirbana_ssh::SshError),
    #[error(transparent)]
    Docker(#[from] Error),
}

impl MachineError {
    pub(crate) fn reading(connection: &Connection, field: impl Into<String>) -> Self { Self::Reading { host: connection.host().to_owned(), field: field.into(), source: None } }

    pub(crate) fn decoding(connection: &Connection, field: impl Into<String>, source: impl core::error::Error + Send + Sync + 'static) -> Self {
        Self::Reading { host: connection.host().to_owned(), field: field.into(), source: Some(Box::new(source)) }
    }

    pub(crate) fn unavailable(connection: &Connection, operation: impl Into<String>) -> Self { Self::Unavailable { host: connection.host().to_owned(), operation: operation.into(), source: None } }
}

impl From<&MachineError> for ExitCode {
    fn from(value: &MachineError) -> Self {
        match value {
            MachineError::Reading { .. } => Self::Protocol,
            MachineError::GpuInventory { .. }
            | MachineError::GpuAssignments { .. }
            | MachineError::GpuCapacity { .. }
            | MachineError::Unavailable { .. } => Self::Unavailable,
            MachineError::Timeout { .. } => Self::TempFail,
            MachineError::Preparation { source, .. } => source.as_ref().into(),
            MachineError::Ssh(source) => source.into(),
            MachineError::Docker(source) => match source {
                Error::RequestTimeoutError => Self::TempFail,
                Error::DockerContextNotFoundError { .. } => Self::Config,
                Error::JsonDataError { .. }
                | Error::APIVersionParseError {}
                | Error::StrParseError { .. }
                | Error::HttpHeaderNotFoundError(_)
                | Error::HttpHeaderToStrError { .. }
                | Error::Base64DecodeError { .. } => Self::Protocol,
                Error::IOError { err } => err.kind().into(),
                _ => Self::Unavailable,
            },
        }
    }
}

fn completed_summary(completed: &[DockerChange]) -> impl fmt::Display {
    fmt::from_fn(move |out| match completed {
        [] => Ok(()),
        [first, more @ ..] => {
            write!(out, " (completed {first}")?;
            more.iter().try_for_each(|step| write!(out, ", {step}"))?;
            out.write_str(")")
        }
    })
}

#[derive(Debug, Clone)]
pub struct Evidence<T>(pub Result<T, Arc<MachineError>>);

impl<T> From<Result<T, MachineError>> for Evidence<T> {
    fn from(result: Result<T, MachineError>) -> Self { Self(result.map_err(Arc::new)) }
}

impl<T: Serialize> Serialize for Evidence<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Unavailable {
            error: String,
        }
        match &self.0 {
            Ok(value) => value.serialize(serializer),
            Err(error) => Unavailable { error: Report::new(error.as_ref()).to_string() }.serialize(serializer),
        }
    }
}
