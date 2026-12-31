use core::{future::ready, mem, num::NonZero};

use bollard::{container::LogOutput, errors::Error};
use futures::{Stream, TryStreamExt};
use zirbana_terminal::capture::Capture;

use crate::errors::DockerError;

// --- [TYPES] ---------------------------------------------------------------------------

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

pub(crate) async fn capture(frames: impl Stream<Item = Result<LogOutput, Error>>, each_end: NonZero<usize>) -> Result<String, DockerError> {
    let mut captured = Capture::new(each_end);
    frames
        .try_for_each(|frame| {
            captured.push(frame.as_ref());
            ready(Ok(()))
        })
        .await?;
    Ok(String::from_utf8_lossy_owned(captured.finish().into()))
}
