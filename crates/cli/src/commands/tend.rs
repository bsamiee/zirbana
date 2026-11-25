//! `zirbana tend`, one sweep of this computer, which the timer of its host runs every 15 minutes (`DESIGN.md` section 08.5, decisions 250 to
//! 252).
//!
//! It reads no definition: it renews each expiring container that traffic renews, then removes each expiring container past its deadline, what a
//! dead session left, probe helpers older than one sweep, and own copies no job names, all under the engine's folder of user scope.

use std::path::Path;

use futures::{StreamExt as _, stream};
use itertools::Itertools as _;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use zirbana_document::Scope;
use zirbana_drivers::docker::deadline::renewed;
use zirbana_drivers::docker::{DriverError, reached};
use zirbana_drivers::tend::{cleared, observed};
use zirbana_planner::access::endpoint;
use zirbana_planner::supervisor::{Own, kept};
use zirbana_planner::tend::{renewing, swept};

use super::plan::{SYSTEM, processors, runtime};
use crate::EngineError;

/// Sweeps this computer once at the instant it starts, with as many Docker calls and files at once as the computer has processors.
///
/// Every renewal runs first, and each record it wrote stands as the deadline in force for the sweep (decisions 226 and 228), which no failed
/// renewal lets run.
pub(crate) fn tend(home: &Path) -> Result<(), EngineError> {
    let (now, bound) = (Timestamp::now(), processors()?);
    let docker = reached(&endpoint(SYSTEM, &kept(Scope::User, home, Own::Folder))).map_err(DriverError::from)?;
    runtime()?.block_on(async {
        let mut observed = observed(&docker, SYSTEM, home, bound).await?;
        let outcomes = stream::iter(renewing(&observed.containers))
            .map(async |(container, name, deadline)| {
                Ok::<_, DriverError>(renewed(&docker, &kept(Scope::User, home, Own::Deadline { name }), container, deadline, now).await?.map(|record| (name.to_owned(), record)))
            })
            .buffer_unordered(bound.get())
            .collect::<Vec<_>>()
            .await;
        let (renewals, failed): (Vec<_>, _) = outcomes.into_iter().partition_result();
        NEVec::try_from_vec(failed).map_or(Ok(()), Err).map_err(EngineError::Docker)?;
        observed.deadlines.extend(renewals.into_iter().flatten());
        tracing::info!(deadlines = observed.deadlines.len(), "renewed expiring containers by their traffic");
        let sweep = swept(&observed, now);
        tracing::info!(containers = sweep.containers.len(), networks = sweep.networks.len(), volumes = sweep.volumes.len(), copies = sweep.copies.len(), "sweeping");
        cleared(&docker, home, sweep, bound).await.map_err(EngineError::Docker)
    })
}
