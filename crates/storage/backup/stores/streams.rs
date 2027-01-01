use core::error::Error;
use std::fs::File;

use futures::{Stream, TryStreamExt};
use tokio::io::AsyncWriteExt;
use zirbana_accounts::{Provider, ProviderError, present};

use super::DOWNLOAD;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn write_to<Chunk: AsRef<[u8]>, Failure: Into<Box<dyn Error + Send + Sync>>>(
    file: File,
    contents: impl Stream<Item = Result<Chunk, Failure>>,
    provider: Provider,
) -> Result<bool, ProviderError> {
    let (contents, failed) = (contents.map_err(ProviderError::sdk(provider, DOWNLOAD)), ProviderError::sdk(provider, DOWNLOAD));
    let written = contents.try_fold(tokio::fs::File::from_std(file), async |mut file, chunk| file.write_all(chunk.as_ref()).await.map(|()| file).map_err(&failed));
    let flushed = async { written.await?.flush().await.map_err(&failed) };
    present(flushed.await).map(|flushed| flushed.is_some())
}
