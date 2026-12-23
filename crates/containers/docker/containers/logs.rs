use core::time::Duration;
use std::collections::VecDeque;

use bollard::query_parameters::LogsOptions;
use futures::TryStreamExt;
use tokio::time::timeout;

use crate::client::Docker;
use crate::errors::DockerError;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn tail_logs(&self, container: &str, lines: usize, bytes: usize, within: Duration) -> Result<String, DockerError> {
        let options = LogsOptions { stderr: true, stdout: true, tail: lines.to_string(), ..LogsOptions::default() };
        timeout(
            within,
            self.api().logs(container, Some(options)).try_fold(VecDeque::new(), |mut tail, frame| {
                let frame = frame.into_bytes();
                let kept = frame.iter().skip(frame.len().saturating_sub(bytes));
                let over = tail.len().saturating_add(kept.len()).saturating_sub(bytes);
                tail.drain(..over);
                tail.extend(kept);
                core::future::ready(Ok(tail))
            }),
        )
        .await
        .map_err(|source| DockerError::TimedOut { subject: container.to_owned(), source })?
        .map(|mut tail| String::from_utf8_lossy(tail.make_contiguous()).trim_end().to_owned())
        .map_err(DockerError::from)
    }
}
