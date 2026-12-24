use core::pin::Pin;
use core::time::Duration;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;

use bollard_buildkit_proto::moby::buildkit::v1::{StatusResponse, Vertex};
use futures::{Stream, StreamExt};
use tokio::time::timeout;
use tonic::Status;

// --- [TYPES] ---------------------------------------------------------------------------

pub type Observer = Arc<dyn Fn(&str, &StatusResponse) + Send + Sync>;

pub(super) struct Progress<'build> {
    name: &'build str,
    observer: Option<&'build Observer>,
    logs: HashMap<String, Vec<u8>>,
    latest: String,
    failures: Vec<Vertex>,
}

impl<'build> Progress<'build> {
    pub(super) fn new(name: &'build str, observer: Option<&'build Observer>) -> Self { Self { name, observer, logs: HashMap::new(), latest: String::new(), failures: Vec::new() } }

    pub(super) async fn drain(&mut self, reports: &mut Pin<&mut impl Stream<Item = Result<StatusResponse, Status>>>) {
        const LIMIT: Duration = Duration::from_secs(2);
        drop(timeout(LIMIT, async { while self.record(reports.next().await) {} }).await);
    }

    pub(super) fn record(&mut self, report: Option<Result<StatusResponse, Status>>) -> bool {
        match report {
            Some(Ok(report)) => {
                self.observer.iter().for_each(|observer| observer(self.name, &report));
                self.update(report);
            }
            Some(Err(error)) => tracing::warn!(build = self.name, %error, "BuildKit stopped sending progress"),
            None => return false,
        }
        true
    }

    pub(super) fn failure(mut self) -> (Option<String>, Box<str>) {
        let written = self.failures.iter().position(|vertex| self.logs.contains_key(&vertex.digest));
        let step = written.or_else(|| self.failures.len().checked_sub(1)).map(|index| self.failures.swap_remove(index));
        let output = step.as_ref().and_then(|vertex| self.logs.get(&vertex.digest)).or_else(|| self.logs.get(&self.latest));
        (step.as_ref().map(|vertex| vertex.name.clone()), String::from_utf8_lossy(output.map_or(&[], Vec::as_slice)).trim_end().into())
    }

    fn update(&mut self, StatusResponse { vertexes, logs, warnings, .. }: StatusResponse) {
        const TAIL: usize = 64 * 1024;
        for vertex in vertexes.into_iter().filter(|vertex| !matches!(vertex.error.as_str(), "" | "canceled" | "context canceled")) {
            if !self.failures.iter().any(|failed| failed.digest == vertex.digest) {
                self.failures.push(vertex);
            }
        }
        for warning in &warnings {
            tracing::warn!(build = self.name, vertex = %warning.vertex, "{}", String::from_utf8_lossy(&warning.short));
        }
        for log in logs {
            let blank = log.msg.trim_ascii().is_empty();
            let output = match self.logs.entry(log.vertex) {
                Entry::Vacant(_) if blank => continue,
                Entry::Occupied(entry) if blank => entry.into_mut(),
                entry => {
                    tracing::info!(build = self.name, vertex = %entry.key(), stream = log.stream, "{}", String::from_utf8_lossy(&log.msg).trim_end());
                    self.latest.clone_from(entry.key());
                    entry.or_default()
                }
            };
            let tail = log.msg.get(log.msg.len().saturating_sub(TAIL)..).unwrap_or_default();
            drop(output.drain(..(output.len() + tail.len()).saturating_sub(TAIL)));
            output.extend_from_slice(tail);
        }
    }
}
