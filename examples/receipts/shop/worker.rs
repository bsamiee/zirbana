use core::error::Error;

use shop::{Orders, resources};
use tokio::signal::unix::{SignalKind, signal};

// --- [ENTRY_POINTS] --------------------------------------------------------------------

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let orders = Orders::connect(&resources::DB.read()?, resources::RECEIPTS.read()?).await?;
    let mut terminated = signal(SignalKind::terminate())?;
    Ok(orders.work(async { _ = terminated.recv().await }).await?)
}
