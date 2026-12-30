use std::collections::BTreeSet;

use futures::future::OptionFuture;
use zirbana::names::Name;
use zirbana_docker::Docker;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;

use crate::DeploymentError;
use crate::continuity::branches;
use crate::errors::refused;
use crate::machines::connections::Connections;
use crate::machines::{filesystems, servers, storage};
use crate::network::Topology;
use crate::network::certificates::deactivate;
use crate::network::ingress::{dns, edge};
use crate::services::hosted;
use crate::state::work::{Infrastructure, Work};
use crate::state::{Claim, Snapshot};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn remove<'docker>(
    connections: &Connections<'_>,
    (claim, state, leaving): (&Claim, &Snapshot, &BTreeSet<Name>),
    dockers: impl IntoIterator<Item = &'docker Docker>,
    step: &mut Step<'_, Infrastructure, DeploymentError>,
) -> Result<Option<Outputs<Infrastructure>>, DeploymentError> {
    let Connections { project, environment, operator } = *connections;
    let address = &step.change.address;
    let work = match &step.change.work {
        Work::None => state.work(address).unwrap_or(&Work::None),
        work => work,
    };
    let accounts = async || operator.supplier_accounts().await;
    let object = || state.removable(address).ok_or_else(|| refused(address, "has no recorded native identity"));
    let removed = match work {
        _ if state.is_borrowed(address) => Outputs::default(),
        Work::Retirement(retirement) => {
            let machine = environment.machines.iter().find(|machine| machine.id == retirement.machine);
            OptionFuture::from(machine.map(|machine| filesystems::exports::release_mounts(operator, state, machine))).await;
            connections.leave_meshes(claim, retirement.machine.name(), None, |member| leaving.contains(member)).await?;
            Box::pin(servers::retire(accounts().await?, &retirement.capacity, retirement.storage, object()?, step)).await?
        }
        Work::Disk(_) | Work::Snapshot(_) | Work::Image(_) | Work::Address(_) | Work::Attachment(_) => Box::pin(storage::perform(connections, state, step)).await?,
        Work::HostedFilesystem(_) | Work::MountTarget(_) => Box::pin(filesystems::hosted::perform(connections, state, step)).await?,
        Work::Network(_) => Box::pin(Topology::new(operator.document, environment, accounts().await?, None).retire(connections, step, state)).await?,
        Work::ArchiveServer(server) => Box::pin(branches::remove(accounts().await?, server, object()?, step)).await?,
        Work::HostedServer(_) => Box::pin(hosted::remove(accounts().await?, object()?, step, state)).await?,
        Work::Zone(_) => Box::pin(dns::release(accounts().await?, step, state)).await?,
        Work::Tunnel(_) => Box::pin(edge::remove((environment, project), accounts().await?, dockers, object()?, step)).await?,
        Work::Message(_) => Outputs::default(),
        Work::Account(_) => deactivate(state, step).await?,
        Work::None
        | Work::Artifacts(_)
        | Work::Process(_)
        | Work::Container(_)
        | Work::Release(_)
        | Work::Server(_)
        | Work::RestoredServer(_)
        | Work::CopiedServer(_)
        | Work::Disposal(_)
        | Work::Database(_)
        | Work::Share(_)
        | Work::Endpoint(_)
        | Work::Machine(_)
        | Work::Login(_)
        | Work::Runtime(_)
        | Work::Daemon(_)
        | Work::Duty(_)
        | Work::Cluster(_)
        | Work::MachineAddition(_)
        | Work::MachineLoss(_)
        | Work::MachineChange(_)
        | Work::Takeover(_)
        | Work::Filesystem(_)
        | Work::Volume(_)
        | Work::Export(_)
        | Work::Unexport(_)
        | Work::Mount(_)
        | Work::Unmount(_)
        | Work::Detachment(_)
        | Work::Membership(_)
        | Work::Mesh(_)
        | Work::Certificate(_)
        | Work::Ingress(_)
        | Work::Routes(_)
        | Work::Route(_)
        | Work::ZoneMove(_)
        | Work::Archive(_)
        | Work::Copying(_)
        | Work::Load(_)
        | Work::Restoration(_)
        | Work::ServerRecovery(_)
        | Work::Rotation(_)
        | Work::Parts(_)
        | Work::Effects(_) => return Ok(None),
    };
    Ok(Some(removed))
}
