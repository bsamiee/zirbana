use core::{future::ready, mem, num::NonZero};

use bollard::{container::LogOutput, errors::Error};
use futures::TryStreamExt;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zirbana_terminal::capture::Capture;

use crate::errors::DockerError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[display(rename_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum Stream {
    Stdout,
    Stderr,
}

#[derive(Debug, Default)]
pub(crate) struct LineBuffer(Vec<u8>);

impl LineBuffer {
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        let parts = bytes.split_inclusive(|&byte| byte == b'\n').filter_map(|part| {
            self.0.extend_from_slice(part);
            self.0.ends_with(b"\n").then(|| mem::take(&mut self.0))
        });
        parts.collect()
    }

    pub(crate) fn finish(&mut self) -> Option<Vec<u8>> { Some(mem::take(&mut self.0)).filter(|rest| !rest.is_empty()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn text(line: &[u8]) -> String { String::from_utf8_lossy(line).lines().collect() }

pub(crate) async fn capture(frames: impl futures::Stream<Item = Result<LogOutput, Error>>, each_end: NonZero<usize>) -> Result<String, DockerError> {
    let mut captured = Capture::new(each_end);
    frames
        .try_for_each(|frame| {
            captured.push(frame.as_ref());
            ready(Ok(()))
        })
        .await?;
    Ok(String::from_utf8_lossy_owned(captured.finish().into()))
}

pub(crate) async fn capture_trimmed(frames: impl futures::Stream<Item = Result<LogOutput, Error>>, bytes: usize) -> Result<String, DockerError> {
    let mut text = capture(frames, NonZero::new(bytes / 2).unwrap_or(NonZero::<usize>::MIN)).await?;
    text.truncate(text.trim_end().len());
    Ok(text)
}
