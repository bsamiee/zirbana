use std::collections::BTreeMap;

use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::Ingress;
use zirbana_docker::Docker;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;

use crate::errors::refused;
use crate::host::{Run, boxed};
use crate::machines::connections::Connections;
use crate::machines::{filesystems, servers, storage};
use crate::network::Topology;
use crate::network::connectivity::Connectivity;
use crate::network::ingress::{dns, edge};
use crate::services::hosted;
use crate::state::work::{Infrastructure, Work};
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, FailureClass, clusters, continuity, retirement};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Steps<'run> {
    pub run: &'run Run,
    pub connections: &'run Connections<'run>,
    pub claim: &'run Claim,
    pub state: &'run Snapshot,
    pub ingress: Option<&'run Ingress>,
    pub connectivity: Option<&'run Connectivity<'run>> = None,
    pub dockers: &'run BTreeMap<Id<{ Kind::Machine }>, Docker> = const { &BTreeMap::new() },
}

impl Steps<'_> {
    pub(crate) async fn perform(
        &self,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
        gateway: Option<&zirbana_ssh::Client>,
        object: Option<&str>,
    ) -> Result<Option<Outputs<Infrastructure>>, DeploymentError> {
        let Self { run, connections, claim, state, ingress, connectivity, dockers } = *self;
        let Connections { environment, operator, .. } = *connections;
        let address = &step.change.address;
        let accounts = async || operator.supplier_accounts().await;
        let performed = match &step.change.work {
            _ if step.change.action == Action::Remove => {
                let retiring = environment.retire_machines.iter().map(|request| request.machine.name().clone()).collect();
                return boxed(|| retirement::removal::remove(connections, (claim, state, &retiring), dockers.values(), step)).await;
            }
            Work::Machine(_) => {
                let machine = environment.machines.iter().find(|machine| Address::from(&machine.id) == *address).ok_or_else(|| refused(address, "has no recorded declaration"))?;
                let has_left = state.retains_work(machine.id.name()) && !claim.current().await?.retains_work(machine.id.name());
                (!has_left).ok_or_else(|| DeploymentError::reported(FailureClass::Retry, "left service after the plan, so its own change decides when its server starts").at(address.clone()))?;
                let topology = Topology::new(operator.document, environment, connections.accounts(machine).await?, ingress);
                boxed(|| servers::converge(connections, machine, object, |identities| topology.attachment(&machine.id, identities), step, state)).await?
            }
            Work::Disk(_) | Work::Snapshot(_) | Work::Image(_) | Work::Address(_) | Work::Attachment(_) | Work::Detachment(_) => boxed(|| storage::perform(connections, state, step)).await?,
            Work::HostedFilesystem(_) | Work::MountTarget(_) => boxed(|| filesystems::hosted::perform(connections, state, step)).await?,
            Work::Network(_) => {
                let topology = Topology::new(operator.document, environment, accounts().await?, ingress);
                match address.segments() {
                    [Segment::Machine(host), Segment::Forwarding] if !topology.forwards(host) => boxed(|| topology.retire(connections, step, state)).await?,
                    _ => boxed(|| topology.converge(gateway, step, state)).await?,
                }
            }
            Work::HostedServer(_) => boxed(|| hosted::acquire((connections, connectivity), claim, state, step)).await?,
            Work::RestoredServer(_) => boxed(|| continuity::restoration::fulfil((run, operator), state, step)).await?,
            Work::Zone(_) => Box::pin(dns::acquire(accounts().await?, step, state)).await?,
            Work::Tunnel(_) => Box::pin(edge::create(environment, accounts().await?, step, state)).await?,
            Work::Message(_) => Outputs::default(),
            Work::Cluster(_) => boxed(|| clusters::namespaces::converge((connections, connectivity), claim, step)).await?,
            Work::None
            | Work::Artifacts(_)
            | Work::Process(_)
            | Work::Container(_)
            | Work::Release(_)
            | Work::Server(_)
            | Work::ArchiveServer(_)
            | Work::CopiedServer(_)
            | Work::Disposal(_)
            | Work::Database(_)
            | Work::Share(_)
            | Work::Endpoint(_)
            | Work::Login(_)
            | Work::Retirement(_)
            | Work::Runtime(_)
            | Work::Daemon(_)
            | Work::Duty(_)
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
            | Work::Membership(_)
            | Work::Mesh(_)
            | Work::Account(_)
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
            | Work::Parts(_)
            | Work::Rotation(_)
            | Work::Effects(_) => return Ok(None),
        };
        Ok(Some(performed))
    }
}
