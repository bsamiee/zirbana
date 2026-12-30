use std::fs::File;
use std::io::{self, Write};
use std::os::unix::fs::FileExt;
use std::sync::nonpoison::Mutex;

use jiff::Timestamp;
use tokio::sync::Notify;
use zirbana::reference::Address;
use zirbana_state::{Claim, Holder, Scope};

use super::{EVENT_PAGE, Entry, Journal, Slot};
use crate::DeploymentError;
use crate::host::progress::{Phase, RunEvent};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Spool {
    attempt: u64,
    file: File,
    write: Mutex<WriteState>,
    ready: Notify,
}

#[derive(Default)]
struct WriteState {
    end: u64,
    closed: bool,
    failure: Option<DeploymentError>,
}

impl Spool {
    pub(super) fn open(attempt: u64) -> io::Result<Self> { Ok(Self { attempt, file: tempfile::tempfile()?, write: Mutex::default(), ready: Notify::new() }) }

    pub(super) fn push(&self, address: Address, phase: Phase) {
        let mut state = self.write.lock();
        let write = |end| {
            let bytes = serde_json::to_vec(&(Timestamp::now(), address, phase))?;
            let size = u64::try_from(bytes.len()).map_err(io::Error::other)?;
            (&self.file).write_all(&size.to_le_bytes())?;
            (&self.file).write_all(&bytes)?;
            Ok::<_, DeploymentError>(end + 8 + size)
        };
        match state.failure.take().map_or_else(|| write(state.end), Err) {
            Ok(end) => state.end = end,
            Err(error) => state.failure = Some(error),
        }
        drop(state);
        self.ready.notify_one();
    }

    pub(super) fn close(&self) {
        self.write.lock().closed = true;
        self.ready.notify_one();
    }

    async fn available(&self, offset: u64) -> Result<Option<u64>, DeploymentError> {
        loop {
            let (end, closed, failure) = {
                let mut state = self.write.lock();
                (state.end, state.closed, state.failure.take())
            };
            match failure {
                Some(error) => break Err(error),
                None if closed || end > offset => break Ok((end > offset).then_some(end)),
                None => self.ready.notified().await,
            }
        }
    }

    fn read(&self, offset: &mut u64, sequence: u64) -> Result<RunEvent, DeploymentError> {
        let mut head = [0; 8];
        self.file.read_exact_at(&mut head, *offset)?;
        let size = u64::from_le_bytes(head);
        let mut bytes = vec![0; usize::try_from(size).map_err(io::Error::other)?];
        self.file.read_exact_at(&mut bytes, *offset + 8)?;
        *offset += 8 + size;
        let mut json = serde_json::Deserializer::from_slice(&bytes);
        let (at, address, phase) = serde_path_to_error::deserialize(&mut json)?;
        json.end()?;
        Ok(RunEvent { attempt: self.attempt, sequence, at, address, phase })
    }

    pub(super) async fn persist(&self, run: &Journal, owner: &Claim<Slot, Entry>, holder: &Holder, mut cursor: u64) -> Result<u64, DeploymentError> {
        let mut offset = 0;
        while self.available(offset).await?.is_some() {
            let number = cursor / EVENT_PAGE;
            let page = run.page(cursor).claim::<u64, RunEvent>(Scope::everything(), holder).await?;
            let flushed = async {
                cursor = page.found().iter().next_back().map_or(cursor, |(last, _)| *last);
                let limit = (number + 1) * EVENT_PAGE;
                while cursor < limit
                    && let Some(end) = self.available(offset).await?
                {
                    owner.require_current().await?;
                    page.update(|draft| {
                        while offset < end && cursor < limit {
                            cursor += 1;
                            draft.set(cursor, Some(self.read(&mut offset, cursor)?))?;
                        }
                        Ok::<_, DeploymentError>(())
                    })
                    .await?;
                }
                Ok(())
            }
            .await;
            DeploymentError::cleaned(flushed, page.release().await.map_err(Into::into))?;
        }
        Ok(cursor)
    }
}
