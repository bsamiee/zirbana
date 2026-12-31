use core::error::Error;

use zirbana_machine::Machine;
use zirbana_ssh_tests::Container;

// --- [MODULES] -------------------------------------------------------------------------

mod cloud_init;
mod debian;
mod facts;
mod files;
mod locks;
mod systems;

// --- [FIXTURES] ------------------------------------------------------------------------

async fn start() -> Result<(Container, Machine), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    Ok((container, client.into()))
}
