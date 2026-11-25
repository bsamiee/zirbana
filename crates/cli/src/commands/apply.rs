//! `zirbana apply [environment]`: makes `local` on this computer match the definition in this directory, printing its plan before carrying it out,
//! and refuses a named environment, whose machines no driver reaches before the machine step (decisions 490 and 491).
//!
//! On a Mac the engine's guest is carried out first under the lock of `colima/start.lock` (decision 415), its homes made and its programs put at
//! their pins before any step (decision 206), since its Docker answers only once it runs. The containers and daemons are then planned against
//! what Docker and the supervisor hold, the engine's own copy is written where it differs from this engine and the `tend` timer that runs it
//! loaded where its files differ (decision 488), the containers carried out by the executor under the bound `--parallel` states or this
//! computer's processors (decisions 399 and 407), and the daemons in their plan's order.

use core::num::NonZero;

use zirbana_document::Scope;
use zirbana_drivers::docker::{changed, colima};
use zirbana_drivers::supervisor;
use zirbana_drivers::tend::copied;
use zirbana_executor::applied;
use zirbana_planner::access::endpoint;
use zirbana_planner::colima::Guest;
use zirbana_planner::docker::Steps;
use zirbana_planner::plan::{Install, Plan};
use zirbana_planner::supervisor::{Own, kept};
use zirbana_resolver::{Os, Resources, resolved};
use zirbana_types::Name;

use super::emit::emitted;
use super::plan::{SYSTEM, changes, docker, folder, install, named, needed, processors, refused, runtime, steps};
use crate::{EngineError, Host, Operation};

/// Carries out the plan of `local` on this computer, with at most `parallel` changes of its containers at once.
pub(crate) fn run(environment: &Name, parallel: Option<NonZero<usize>>, host: &Host) -> Result<(), EngineError> {
    let (_, document) = emitted()?;
    if named(&document, environment)?.is_some() {
        return Err(EngineError::Unplaced { environment: environment.clone() });
    }
    let Resources { containers: resolved, daemons: supervised, instances: _ } = resolved(&document, SYSTEM).map_err(refused)?;
    let bound = parallel.map_or_else(processors, Ok)?;
    runtime()?.block_on(async {
        let folder = folder(host);
        // A guest that runs for no container stays as it is, since Docker starts only for a command that needs it (decision 208).
        let (guest, _held) = match SYSTEM {
            Os::Macos => {
                let held = colima::locked(&folder).await.map_err(|source| EngineError::Io { operation: Operation::Lock("colima/start.lock"), source })?;
                let (invocation, guest) = needed(&document, host).await?;
                let guest = Some(guest).filter(|guest| !(resolved.is_empty() && *guest == Guest::Start));
                if let Some(guest) = guest {
                    colima::prepared(&invocation, &folder).await?;
                    colima::carried(guest, invocation, &folder, &host.path).await?;
                }
                (guest, Some(held))
            }
            Os::Linux => (None, None),
        };
        // Docker is reached where a container wants it or where it runs, to remove what the backend holds there, and is installed for a container
        // alone; run again under group `docker`, the command keeps its bound.
        let reach = match SYSTEM {
            Os::Macos => guest.is_some(),
            Os::Linux => !resolved.is_empty() || fs_err::tokio::try_exists(endpoint(SYSTEM, &folder)).await?,
        };
        let bound_text = bound.to_string();
        let docker = if reach { Some(docker(host, &["apply", "local", "--parallel", &bound_text]).await?) } else { None };
        let planned = match &docker {
            Some(docker) => steps(docker, &document.backend, &resolved, bound).await?,
            None => Steps::default(),
        };
        let plan = Plan::Local { guest, install: install(host).await?, containers: Some(planned), daemons: changes(host, &document.backend, environment, supervised).await? };
        crate::printed("the plan", plan.to_string().as_bytes())?;
        // A plan of `local` carries out the engine's install, its containers, then its daemons, each daemon's change logged as it ends.
        let Plan::Local { guest: _, install: Install { version, differs, timer }, containers, daemons } = plan else { return Ok(()) };
        if differs {
            copied(&std::env::current_exe()?, &kept(Scope::User, &host.home.home, Own::Engine { version: &version })).await?;
        }
        supervisor::changed(SYSTEM, &host.home.home, &timer).await?;
        tracing::info!(version, "installed the engine's own copy and its timer");
        if let (Some(docker), Some(containers)) = (&docker, containers) {
            applied(async |change| Box::pin(changed(docker, change)).await, bound, containers).await.map_err(EngineError::Docker)?;
            tracing::info!(bound, "carried out the containers' steps");
        }
        for change in &daemons {
            supervisor::changed(SYSTEM, &host.home.home, change).await?;
            tracing::info!(daemon = change.name, "changed");
        }
        Ok(())
    })
}
