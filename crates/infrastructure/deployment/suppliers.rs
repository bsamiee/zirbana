use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use zirbana::machine::{Machine, Retirement};
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana::route::Ingress;
use zirbana_docker::ProjectClient;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;

use crate::continuity::branches;
use crate::errors::refused;
use crate::host::boxed;
use crate::machines::servers;
use crate::network::connectivity::Connectivity;
use crate::operator::Claimed;
use crate::state::Snapshot;
use crate::state::work::branches::ArchiveServer;
use crate::state::work::servers::ServerCopy;
use crate::state::work::steps::StepKind;
use crate::state::work::{Infrastructure, SupplierKind, Work};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Suppliers<'run> {
    pub claimed: Claimed<'run>,
    pub state: &'run Snapshot,
    pub ingress: Option<&'run Ingress>,
    pub connectivity: Option<&'run Connectivity<'run>> = None,
    pub dockers: &'run BTreeMap<Name, ProjectClient> = const { &BTreeMap::new() },
    pub leaving: BTreeSet<Name> = BTreeSet::new(),
}

impl Suppliers<'_> {
    pub(crate) async fn perform(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, gateway: Option<&zirbana_ssh::Client>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let &Self { claimed, state, ingress, connectivity, dockers, .. } = self;
        let (address, is_removed) = (&step.change.address, step.change.action == Action::Remove);
        let work = match &step.change.work {
            Work::None if is_removed => state.work(address).unwrap_or(&Work::None),
            work => work,
        };
        let object = || state.removable(address).ok_or_else(|| refused(address, "has no recorded native identity"));
        let unheld = || refused(address, "names nothing a supplier holds");
        if matches!(work, Work::Message(_)) || is_removed && state.is_borrowed(address) {
            return Ok(Outputs::default());
        }
        match (work.at_supplier().ok_or_else(unheld)?, is_removed) {
            // --- [MACHINES]
            (SupplierKind::Machine, false) => {
                let machine = claimed.require::<Machine>(&Id::<{ Kind::Machine }>::try_from(address)?)?;
                let has_left = state.retains_work(machine.id.name()) && !claimed.claim.current().await?.retains_work(machine.id.name());
                (!has_left).ok_or_else(|| DeploymentError::reported(FailureClass::Retry, "left service after the plan, so its own change decides when its server starts").at(address.clone()))?;
                let topology = claimed.topology(state, ingress);
                boxed(|| claimed.converge_server(machine, |identities| topology.attachment(&machine.id, identities), step, state)).await
            }
            (SupplierKind::Retirement, true) => {
                let retirement = work.of::<Retirement>().ok_or_else(unheld)?;
                let leaves = |member: &Name| self.leaving.contains(member) || claimed.environment.retire_machines.iter().any(|request| request.machine.name() == member);
                let machine = claimed.find(&retirement.machine);
                OptionFuture::from(machine.map(|machine| claimed.release_mounts(state, machine))).await;
                claimed.leave_meshes(retirement.machine.name(), None, leaves).await?;
                let object = object()?;
                boxed(|| servers::retire(&claimed.accounts, &retirement.capacity, retirement.storage, object, step)).await
            }
            (SupplierKind::Cluster, false) => boxed(|| claimed.converge_cluster(connectivity, step)).await,

            // --- [STORAGE]
            (SupplierKind::Disk | SupplierKind::Snapshot | SupplierKind::Image | SupplierKind::Address | SupplierKind::Attachment, _) | (SupplierKind::Detachment, false) =>
                boxed(|| claimed.change_asset(state, step)).await,
            (SupplierKind::HostedFilesystem | SupplierKind::MountTarget, _) => boxed(|| claimed.change_shared_filesystem(state, step)).await,

            // --- [NETWORKS]
            (SupplierKind::Network, _) => {
                let topology = claimed.topology(state, ingress);
                let is_retired = is_removed || matches!(StepKind::of(address), Some(StepKind::Forwarding(host)) if !topology.forwards(host));
                if is_retired { boxed(|| topology.retire(step)).await } else { boxed(|| topology.converge(gateway, step)).await }
            }
            (SupplierKind::Zone, false) => boxed(|| claimed.acquire_zone(step, state)).await,
            (SupplierKind::Zone, true) => boxed(|| claimed.release_zone(step, state)).await,
            (SupplierKind::Tunnel, false) => boxed(|| claimed.create_tunnel(step, state)).await,
            (SupplierKind::Tunnel, true) => {
                let object = object()?;
                boxed(|| claimed.remove_tunnel(dockers.values(), object, step)).await
            }
            (SupplierKind::Account, true) => state.deactivate_account(step).await,

            // --- [SERVERS]
            (SupplierKind::HostedServer, false) => boxed(|| claimed.acquire_hosted_server(connectivity, state, step)).await,
            (SupplierKind::HostedServer, true) => {
                let object = object()?;
                boxed(|| claimed.remove_hosted_server(object, step, state)).await
            }
            (SupplierKind::RestoredServer, false) => boxed(|| claimed.order_restored_server(state, step)).await,
            (SupplierKind::ArchiveServer | SupplierKind::ServerCopy, true) => {
                let (server, copy, object) = (work.of::<ArchiveServer>(), work.of::<ServerCopy>(), object()?);
                let offering = server.map(|server| &server.offering).or(copy.map(|copy| &copy.offering)).ok_or_else(unheld)?;
                boxed(|| branches::remove(&claimed.accounts, offering, object, step)).await
            }

            // --- [OTHERS]
            (SupplierKind::Machine | SupplierKind::Cluster | SupplierKind::Detachment | SupplierKind::RestoredServer, true)
            | (SupplierKind::Retirement | SupplierKind::Account | SupplierKind::ArchiveServer | SupplierKind::ServerCopy, false) => Err(unheld()),
        }
    }
}
