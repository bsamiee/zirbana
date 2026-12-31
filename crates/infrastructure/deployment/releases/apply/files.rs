use std::collections::BTreeSet;

use futures::future::OptionFuture;
use itertools::Itertools;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana::volume::Volume;
use zirbana_machine::Machine;
use zirbana_placement::candidates::Assignment;
use zirbana_provisioning::desired::Desired;
use zirbana_provisioning::execution::{Execution, Step};
use zirbana_provisioning::graph::{Action, Change, Graph, Reason};
use zirbana_provisioning::outputs::Outputs;

use super::Deploying;
use crate::DeploymentError;
use crate::application::Platform;
use crate::changes::execution::Executor;
use crate::errors::refused;
use crate::host::first_success;
use crate::machines::filesystems::{exports, mounts};
use crate::state::Identities;
use crate::state::work::filesystems::{DiskExport, Unexport};
use crate::state::work::steps::StepKind;
use crate::state::work::{Infrastructure, Work};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Deploying<'_> {
    pub(super) async fn restore_files(&self, execution: &Execution<Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let state = self.claimed.state();
        let Some((environment, filesystems)) = self.claimed.remaining_exports(&state, &execution.unfinished.keys().cloned().collect()) else { return Ok(()) };
        let operator = self.claimed.with_environment(&environment);
        let connectivity = operator.connectivity(&self.placement, &state, self.reports());
        let is_kept = |desired: &Desired<Infrastructure>| matches!(desired.work, Work::Export(_) | Work::Mount(_)) && filesystems.iter().any(|filesystem| filesystem.contains(&desired.address));
        let changes = exports::changes(&connectivity).into_iter().chain(mounts::changes(&connectivity)).filter(is_kept).map(|Desired { address, work, .. }| {
            let server = address.owner();
            let dependencies = (server != address).then(|| (server, BTreeSet::new())).into_iter().collect();
            Change { dependencies, reason: Reason::Unfinished, ..state.change(address, Action::Update, work) }
        });
        let executor = Executor { claimed: self.claimed.context(), machines: &self.claimed.environment.machines, .. };
        executor.execute(Graph::new(changes, &state.records)?, async |step| Box::pin(self.change_files(&environment, step)).await).await.completed().map(drop)
    }

    pub(super) async fn change_files(&self, environment: &Environment, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (state, address) = (self.claimed.state(), &step.change.address);
        let operator = self.claimed.with_environment(environment);
        let connectivity = operator.connectivity(&self.placement, &state, self.reports());
        match (StepKind::of(address), &step.change.work) {
            (Some(kind @ (StepKind::Mount(_, on) | StepKind::MountRelease(_, on))), _) => {
                let client = Box::pin(self.claimed.first_login(self.host(on)?.machine, Identities::of(&state, step))).await?.into();
                match (kind, step.change.action) {
                    (StepKind::MountRelease(..), _) => mounts::unmount(&self.claimed, &client, step).await,
                    (_, Action::Remove) => mounts::release(&client, step).await,
                    _ => mounts::mount(&self.claimed, &client, &connectivity, step).await,
                }
            }
            (_, Work::Export(export)) => {
                let host = self.host(export.on.name())?;
                let (client, facts) = host.reported()?;
                self.claimed.export(&connectivity, host.machine, client, facts, step).await
            }
            (_, work) => {
                let recorded = state.work_of::<DiskExport>(&address.owner()).map(|export| &export.on);
                let serving = work.of::<Unexport>().map(|unexport| &unexport.on).or(recorded).filter(|server| !state.target(server.name()).is_down());
                let host = serving.and_then(|server| self.hosts.get(server.name()));
                let login = OptionFuture::from(host.map(|host| Box::pin(self.claimed.first_login(host.machine, Identities::of(&state, step))))).await.transpose()?;
                operator.unexport(&state, login.map(Machine::from).as_ref(), step).await
            }
        }
    }

    // --- [VOLUMES]

    pub(super) async fn mount_volume(&self, on: &Name, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let runtime = self.host(on)?.ready()?;
        match step.change.action {
            Action::Remove => self.claimed.unmount_volume(&runtime.docker, &step.change.address).await,
            _ => self.claimed.mount_volume(&runtime.docker, &step.change.address).await,
        }
    }

    pub(super) async fn open_volume(&self, volume: &Volume<Assignment>, filesystem: &Id<{ Kind::SharedFilesystem }>, request: Uuid) -> Result<(), DeploymentError> {
        let state = self.claimed.state();
        let mounted = volume.on.machines().filter(|on| state.shared_mount(filesystem, on.name()).is_ok());
        let mounted = mounted.sorted_by_key(|on| state.file_server(filesystem) != Some(*on));
        let unmounted = || refused(&(&volume.id).into(), format!("needs {filesystem}, which none of its machines has mounted"));
        first_success(mounted, async |on| self.provide_volume(volume, on, request).await).await?.ok_or_else(unmounted)
    }
}
