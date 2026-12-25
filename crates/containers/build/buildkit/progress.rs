use std::collections::BTreeMap;
use std::error::Report;
use std::sync::Arc;

use bollard_buildkit_proto::moby::buildkit::v1::{SolveResponse, StatusResponse, Vertex, VertexLog};
use tonic::Status;

use crate::errors::BuildError;

// --- [TYPES] ---------------------------------------------------------------------------

pub type Observer = Arc<dyn Fn(&str, &StatusResponse) + Send + Sync>;

#[derive(Default)]
struct Step {
    name: String,
    error: String,
    output: Vec<u8>,
}

pub(super) struct Progress<'build> {
    name: &'build str,
    observer: Option<&'build Observer>,
    steps: BTreeMap<String, Step>,
}

impl<'build> Progress<'build> {
    pub(super) const fn new(name: &'build str, observer: Option<&'build Observer>) -> Self { Self { name, observer, steps: BTreeMap::new() } }

    pub(super) fn after(self, report: Result<StatusResponse, Status>) -> Self {
        match report {
            Ok(report) => {
                self.observer.iter().for_each(|observer| observer(self.name, &report));
                self.with(report)
            }
            Err(error) => {
                tracing::warn!(build = self.name, error = %Report::new(error), "BuildKit stopped sending progress");
                self
            }
        }
    }

    pub(super) fn finish(self, answer: Result<SolveResponse, Status>) -> Result<SolveResponse, BuildError> {
        let failed = self.steps.into_values().filter(|step| !step.error.is_empty());
        match answer {
            Ok(response) => {
                failed.for_each(|step| tracing::warn!(build = self.name, step = %step.name, error = %step.error, "BuildKit finished the build without this step"));
                Ok(response)
            }
            Err(status) => {
                let cause = failed.filter(|step| status.message().contains(&step.error)).max_by_key(|step| step.error.len());
                let (step, output) = cause.map_or_default(|step| (Some(step.name), String::from_utf8_lossy(&step.output).trim().into()));
                Err(BuildError::Solve { name: self.name.to_owned(), step, output, status: Box::new(status) })
            }
        }
    }

    fn with(mut self, StatusResponse { vertexes, logs, warnings, .. }: StatusResponse) -> Self {
        const TAIL: usize = 64 * 1024;
        for Vertex { digest, name, error, .. } in vertexes {
            let step = self.steps.entry(digest).or_default();
            step.name = name;
            step.error = Some(error).filter(|error| !error.ends_with("context canceled")).unwrap_or_default();
        }
        for VertexLog { vertex, stream, msg, .. } in logs {
            let step = self.steps.entry(vertex).or_default();
            if !msg.trim_ascii().is_empty() {
                tracing::info!(build = self.name, step = %step.name, stream, "{}", String::from_utf8_lossy(&msg).trim_end());
            }
            step.output.extend_from_slice(&msg);
            let surplus = step.output.len().saturating_sub(TAIL);
            drop(step.output.drain(..surplus));
        }
        for warning in warnings {
            let step = self.steps.get(&warning.vertex).map_or("", |step| step.name.as_str());
            tracing::warn!(build = self.name, step, "{}", String::from_utf8_lossy(&warning.short));
        }
        self
    }
}
