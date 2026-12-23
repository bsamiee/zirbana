use core::pin::Pin;
use core::time::Duration;
use std::collections::HashMap;
use std::collections::hash_map::Entry;

use bollard_buildkit_proto::moby::buildkit::v1::StatusResponse;
use futures::{Stream, StreamExt};
use tokio::time::timeout;
use tonic::Status;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Progress<'build> {
    name: &'build str,
    logs: HashMap<String, Vec<u8>>,
    latest: String,
    failures: Vec<String>,
}

impl<'build> Progress<'build> {
    pub(super) fn new(name: &'build str) -> Self { Self { name, logs: HashMap::new(), latest: String::new(), failures: Vec::new() } }

    pub(super) async fn drain(&mut self, reports: &mut Pin<&mut impl Stream<Item = Result<StatusResponse, Status>>>) {
        const LIMIT: Duration = Duration::from_secs(2);
        drop(timeout(LIMIT, async { while self.record(reports.next().await) {} }).await);
    }

    pub(super) fn record(&mut self, report: Option<Result<StatusResponse, Status>>) -> bool {
        match report {
            Some(Ok(report)) => self.update(report),
            Some(Err(error)) => tracing::warn!(build = self.name, %error, "BuildKit stopped sending progress"),
            None => return false,
        }
        true
    }

    pub(super) fn failure(&self) -> String {
        let output = self.failures.iter().find_map(|vertex| self.logs.get(vertex)).or_else(|| self.logs.get(&self.latest));
        String::from_utf8_lossy(output.map_or(&[], Vec::as_slice)).trim_end().to_owned()
    }

    fn update(&mut self, StatusResponse { vertexes, logs, warnings, .. }: StatusResponse) {
        const TAIL: usize = 64 * 1024;
        for vertex in vertexes.into_iter().filter(|vertex| !matches!(vertex.error.as_str(), "" | "canceled" | "context canceled")) {
            if !self.failures.contains(&vertex.digest) {
                self.failures.push(vertex.digest);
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
