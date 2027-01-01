use core::time::Duration;
use std::io;

use tokio::io::AsyncReadExt;

// --- [MODULES] -------------------------------------------------------------------------

mod forwarding;
mod sessions;

// --- [VALUES] --------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(30);

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn read<const LENGTH: usize>(mut stream: impl AsyncReadExt + Unpin) -> io::Result<[u8; LENGTH]> {
    let mut bytes = [0; LENGTH];
    stream.read_exact(&mut bytes).await.map(|_| bytes)
}
