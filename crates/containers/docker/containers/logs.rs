use core::time::Duration;
use std::collections::VecDeque;

use bollard::query_parameters::LogsOptions;
use futures::TryStreamExt;

use crate::client::{Docker, within};
use crate::errors::DockerError;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Docker {
    pub async fn tail_logs(&self, container: &str, lines: usize, bytes: usize, limit: Duration) -> Result<String, DockerError> {
        let options = LogsOptions { stderr: true, stdout: true, tail: lines.to_string(), ..LogsOptions::default() };
        let collected = self.api().logs(container, Some(options)).try_fold(VecDeque::new(), async |mut tail, frame| {
            let frame = frame.into_bytes();
            let kept = frame.iter().skip(frame.len().saturating_sub(bytes));
            let over = tail.len().saturating_add(kept.len()).saturating_sub(bytes);
            tail.drain(..over);
            tail.extend(kept);
            Ok(tail)
        });
        Ok(String::from_utf8_lossy(within(limit, container, collected).await?.make_contiguous()).trim_end().to_owned())
    }
}
