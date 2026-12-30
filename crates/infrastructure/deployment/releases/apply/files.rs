use std::collections::BTreeSet;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::volume::Volume;
use zirbana_machine::Machine;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::{Action, Change, Graph, Reason};
use zirbana_provisioning::outputs::Outputs;

use super::Deploying;
use crate::DeploymentError;
use crate::changes::execution::Executor;
use crate::changes::{DesiredChange, change};
use crate::containers::volumes::shared;
use crate::continuity::replacement::Machines;
use crate::errors::refused;
use crate::machines::filesystems::{self, exports, mounts};
use crate::network::connectivity::Connectivity;
use crate::state::work::filesystems::{DiskExport, Unexport};
use crate::state::work::{Infrastructure, Resource, Work};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Deploying<'_> {
    pub(super) async fn restore_files(&self, unfinished: &BTreeSet<Address>) -> Vec<DeploymentError> {
        let state = self.claim.state();
        let Some((environment, filesystems)) = exports::staying(self.named, &state, unfinished) else { return Vec::new() };
        let connectivity = Connectivity { environment: &environment, ..self.connectivity_with(&state, |_| None) };
        let is_kept = |desired: &DesiredChange| matches!(desired.work, Work::Export(_) | Work::Mount(_)) && filesystems.iter().any(|filesystem| filesystem.contains(&desired.address));
        let changes = exports::changes(&connectivity).into_iter().chain(mounts::changes(&connectivity)).filter(is_kept).map(|DesiredChange { address, work, .. }| {
            let server = Address::from(address.root().clone());
            let dependencies = (server != address).then(|| (server, BTreeSet::new())).into_iter().collect();
            Change { dependencies, reason: Reason::Unfinished, ..change(&state, address, Action::Update, work) }
        });
        let restoring = async {
            let graph = Graph::new(changes, &state.records)?;
            let executor = Executor { run: self.run, claim: self.claim, machines: &self.named.machines, .. };
            executor.execute(graph, async |step| Box::pin(self.change_files(&environment, step)).await).await.completed()
        };
        restoring.await.err().into_iter().collect()
    }

    pub(super) async fn change_files(&self, environment: &Environment, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let state = self.claim.state();
        let connectivity = Connectivity { environment, ..self.connectivity_with(&state, |_| None) };
        match (step.change.address.segments(), &step.change.work) {
            ([_, Segment::Machine(on), rest @ ..], _) => {
                let client = self.login(self.host(on)?, step).await?.into();
                let machines = Machines::new(&self.operator, &state, self.claim, self.bound);
                match (rest, step.change.action) {
                    ([Segment::Release], _) => mounts::unmount(self.run, &machines, &client, step).await,
                    (_, Action::Remove) => mounts::release(&client, step).await,
                    _ => mounts::mount(self.run, &machines, &client, &connectivity, step).await,
                }
            }
            (_, Work::Export(export)) => {
                let host = self.host(export.on.name())?;
                let (client, facts) = host.reported()?;
                exports::export(self.claim, &connectivity, (host.machine, client, facts), step).await
            }
            ([filesystem, ..], work) => {
                let recorded = state.work(&filesystem.clone().into()).and_then(DiskExport::work).map(|export| &export.on);
                let serving = Unexport::work(work).map(|unexport| &unexport.from).or(recorded).filter(|server| !state.is_down(server.name()));
                let login = OptionFuture::from(serving.and_then(|server| self.hosts.get(server.name())).map(|host| self.login(host, step))).await.transpose()?;
                exports::unexport(environment, &state, login.map(Machine::from).as_ref(), step).await
            }
            ([], _) => Err(refused(&step.change.address, "names no shared filesystem")),
        }
    }

    // --- [VOLUMES]

    pub(super) async fn mount_volume(&self, on: &Name, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let runtime = self.host(on)?.ready()?;
        let machine = runtime.connection.clone().into();
        match step.change.action {
            Action::Remove => shared::withdraw(&self.operator, self.claim, &runtime.docker, &machine, &step.change.address).await,
            _ => shared::prepare(self.run, &self.operator, self.claim, &runtime.docker, &machine, &step.change.address).await,
        }
    }

    pub(super) async fn open_volume(&self, volume: &Volume<BTreeSet<ComputeTarget>>, filesystem: &Id<{ Kind::SharedFilesystem }>, request: Uuid) -> Result<(), DeploymentError> {
        let state = self.claim.state();
        let mounted = volume.on.iter().filter_map(ComputeTarget::try_as_machine_ref).filter(|on| filesystems::mounted(&state, filesystem, on.name()).is_ok());
        let mounted = mounted.sorted_by_key(|on| filesystems::server(&state, filesystem) != Some(*on));
        let unmounted = refused(&(&volume.id).into(), format!("needs {filesystem}, which none of its machines has mounted"));
        let opening = stream::iter(mounted).fold(Err(unmounted), async |opened, on| match opened {
            Ok(()) => Ok(()),
            Err(_) => shared::open(self.claim, &self.operator.project, volume, (on, &self.host(on.name())?.ready()?.connection.clone().into()), request).await,
        });
        opening.await
    }
}
