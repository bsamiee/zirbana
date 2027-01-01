use core::error::Error;

use zirbana_machine::Machine;
use zirbana_ssh_tests::Container;

// --- [MODULES] -------------------------------------------------------------------------

mod changes;
mod cloud_init;
mod connections;
mod facts;
mod files;

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn start() -> Result<(Container, Machine), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    Ok((container, client.into()))
}
