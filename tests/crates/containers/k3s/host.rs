use core::error::Error;
use core::time::Duration;
use std::collections::BTreeSet;

use zirbana_k3s::Members;
use zirbana_k3s::configuration::NodeName;
use zirbana_k3s::membership::Action;

// --- [MODULES] -------------------------------------------------------------------------

mod recovery;
mod removal;
mod replacement;
mod upgrade;

// --- [VALUES] --------------------------------------------------------------------------

const MARKS: &str = "k3s kubectl get configmaps kept late --ignore-not-found --output=name";

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn stop_before(members: Members<'_>, is_reached: impl Fn(&Action) -> bool) -> Result<(), Box<dyn Error + Send + Sync>> {
    let mut convergence = members.converge(Duration::from_mins(5));
    while !is_reached(&convergence.next().await??.ok_or("the cluster settled before")?) {}
    Ok(())
}

async fn voters(members: Members<'_>) -> Result<BTreeSet<NodeName>, Box<dyn Error + Send + Sync>> {
    Ok(members.observe().await?.nodes.into_iter().filter(|(_, status)| status.votes()).map(|(node, _)| node).collect())
}
