use std::path::Path;

use futures::{StreamExt as _, stream};
use itertools::Itertools as _;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use zirbana_document::Scope;
use zirbana_drivers::docker::deadline::renewed;
use zirbana_drivers::docker::{DriverError, reached};
use zirbana_drivers::tend::{cleared, held, observed, tidied};
use zirbana_planner::access::endpoint;
use zirbana_planner::folder::{Own, kept};
use zirbana_planner::tend::{renewing, swept, trimmed};

use crate::{EngineError, SYSTEM, processors, runtime};

pub(crate) fn run(scope: Scope, home: &Path) -> Result<(), EngineError> {
    let (now, bound) = (Timestamp::now(), processors()?);
    runtime()?.block_on(async {
        let trimming = async {
            let trim = trimmed(SYSTEM, &held(SYSTEM, scope, home).await.map_err(|failed| NEVec::new(failed.into()))?);
            tracing::info!(copies = trim.copies.len(), rotated = trim.rotated.len(), removed = trim.removed.len(), "trimming the engine's folder");
            tidied(scope, home, trim, bound).await
        };
        let sweeping = async {
            let docker = reached(&endpoint(SYSTEM, &kept(scope, home, Own::Folder))).map_err(|failed| NEVec::new(failed.into()))?;
            let mut observed = observed(&docker, scope, home, bound).await.map_err(NEVec::new)?;
            let outcomes = stream::iter(renewing(&observed.containers))
                .map(async |(container, name, deadline)| {
                    Ok::<_, DriverError>(renewed(&docker, &kept(scope, home, Own::Deadline { name }), container, deadline, now).await?.map(|record| (name.to_owned(), record)))
                })
                .buffer_unordered(bound.get())
                .collect::<Vec<_>>()
                .await;
            let (renewals, failed): (Vec<_>, _) = outcomes.into_iter().partition_result();
            NEVec::try_from_vec(failed).map_or(Ok(()), Err)?;
            observed.deadlines.extend(renewals.into_iter().flatten());
            tracing::info!(deadlines = observed.deadlines.len(), "renewed expiring containers by their traffic");
            let sweep = swept(&observed, now);
            tracing::info!(containers = sweep.containers.len(), networks = sweep.networks.len(), volumes = sweep.volumes.len(), deadlines = sweep.deadlines.len(), "sweeping");
            cleared(&docker, scope, home, sweep, bound).await
        };
        let failed = [trimming.await, sweeping.await].into_iter().filter_map(Result::err).flatten().collect::<Vec<_>>();
        NEVec::try_from_vec(failed).map_or(Ok(()), |failed| Err(EngineError::Docker(failed)))
    })
}
