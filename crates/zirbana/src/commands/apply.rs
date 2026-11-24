//! `zirbana apply`: makes `local` on this computer match the definition in this directory, printing its plan before carrying it out.
//!
//! On a Mac the engine's guest is carried out first under the lock of `colima/start.lock` (decision 415), its homes made and its programs put at
//! their pins before any step (decision 206), since its Docker answers only once it runs. The containers and daemons are then planned against
//! what Docker and the supervisor hold, the containers carried out by the executor under a bound of this computer's processors (decisions 399
//! and 407), and the daemons in their plan's order.

use zirbana_drivers::docker::{changed, colima};
use zirbana_drivers::supervisor;
use zirbana_executor::applied;
use zirbana_planner::plan::Plan;
use zirbana_resolver::{Os, Resources};

use super::plan::{Host, SYSTEM, changes, defined, docker, folder, needed, processors, runtime, steps};
use crate::{EngineError, Operation};

/// Carries out the plan of `local` on this computer.
pub(crate) fn run(host: &Host) -> Result<(), EngineError> {
    let (document, Resources { containers: resolved, daemons: supervised, instances: _ }) = defined()?;
    let bound = processors()?;
    runtime()?.block_on(async {
        let folder = folder(host);
        let (guest, _held) = match SYSTEM {
            Os::Macos => {
                let held = colima::locked(&folder).await.map_err(|source| EngineError::Io { operation: Operation::Lock, source })?;
                let (invocation, guest) = needed(&document, host).await?;
                colima::prepared(&invocation, &folder).await?;
                colima::carried(guest, invocation, &folder, &host.path).await?;
                (Some(guest), Some(held))
            }
            Os::Linux => (None, None),
        };
        let docker = docker(host, &["apply"]).await?;
        let plan = Plan { guest, containers: Some(steps(&docker, &document.backend, &resolved).await?), daemons: changes(host, &document.backend, supervised).await? };
        crate::printed("the plan", plan.to_string().as_bytes())?;
        let Plan { guest: _, containers, daemons } = plan;
        if let Some(containers) = containers {
            applied(async |change| Box::pin(changed(&docker, change)).await, bound, containers).await.map_err(EngineError::Applied)?;
        }
        for change in &daemons {
            supervisor::changed(SYSTEM, &host.home, change).await?;
        }
        Ok(())
    })
}
