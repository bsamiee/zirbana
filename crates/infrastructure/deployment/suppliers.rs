use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::future::OptionFuture;
use zirbana::machine::{Machine, Retirement};
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_accounts::{ObjectReference, Supplier};
use zirbana_dns::ZoneProvider;
use zirbana_dns::zones::Zone;
use zirbana_docker::ProjectClient;
use zirbana_edge::Tunnels;
use zirbana_managed_databases::{DatabaseService, servers::Server};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_volumes::filesystems::{MountTarget, SharedFilesystem};
use zirbana_volumes::offers::Offers;

use crate::changes::objects::withdraw;
use crate::errors::refused;
use crate::host::boxed;
use crate::machines::servers;
use crate::machines::storage::AssetWork;
use crate::network::connectivity::Connectivity;
use crate::operator::{Claimed, Operator};
use crate::state::work::branches::ArchiveServer;
use crate::state::work::servers::{HostedServer, RestoredServer, ServerCopy};
use crate::state::work::steps::StepKind;
use crate::state::work::{Infrastructure, SupplierKind, Work};
use crate::state::{Identities, Snapshot};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Suppliers<'run> {
    pub claimed: Claimed<'run>,
    pub state: &'run Snapshot,
    pub connectivity: Option<&'run Connectivity<'run>> = None,
    pub dockers: &'run BTreeMap<Name, ProjectClient> = const { &BTreeMap::new() },
    pub leaving: BTreeSet<Name> = BTreeSet::new(),
}

impl Suppliers<'_> {
    pub(crate) async fn perform(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, gateway: Option<&zirbana_ssh::Client>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let &Self { claimed, state, connectivity, dockers, .. } = self;
        let (address, is_removed) = (&step.change.address, step.change.action == Action::Remove);
        let work = match &step.change.work {
            Work::None if is_removed => state.work(address).unwrap_or(&Work::None),
            work => work,
        };
        let object = || state.removable(address).ok_or_else(|| refused(address, "has no recorded native identity"));
        let unheld = || refused(address, "names nothing a supplier holds");
        let asset = async |step: &Step<'_, _, _>| claimed.asset(&address.owner(), Identities::of(state, step)).await;
        let filesystem = async |step: &Step<'_, _, _>| claimed.hosted_filesystem(address, Identities::of(state, step)).await;
        if matches!(work, Work::Message(_)) || is_removed && state.is_borrowed(address) {
            return Ok(Outputs::default());
        }
        match (work.at_supplier().ok_or_else(unheld)?, is_removed) {
            // --- [MACHINES]
            (SupplierKind::Machine, false) => {
                let machine = claimed.require::<Machine>(address)?;
                let has_left = state.target(machine.id.name()).retains_work() && !claimed.claim.current().await?.target(machine.id.name()).retains_work();
                (!has_left).ok_or_else(|| DeploymentError::reported(FailureClass::Retry, "left service after the plan, so its own change decides when its server starts").at(address.clone()))?;
                boxed(|| claimed.converge_server(machine, step, state)).await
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
            (SupplierKind::Disk | SupplierKind::Snapshot | SupplierKind::Image | SupplierKind::Address, false) => boxed(async || asset(step).await?.acquire(state, step).await).await,
            (SupplierKind::Attachment, false) => boxed(async || asset(step).await?.attach(step).await).await,
            (SupplierKind::Attachment, true) => boxed(async || asset(step).await?.detach(step).await).await,
            (SupplierKind::Detachment, false) => boxed(async || asset(step).await?.leave(state, step).await).await,
            (SupplierKind::HostedFilesystem, false) => boxed(async || filesystem(step).await?.acquire(state, step).await).await,
            (SupplierKind::MountTarget, false) => boxed(async || filesystem(step).await?.acquire_target(state, step).await).await,

            // --- [NETWORKS]
            (SupplierKind::Network, _) => {
                let topology = claimed.topology(state);
                let is_retired = is_removed || matches!(StepKind::of(address), Some(StepKind::Forwarding(host)) if !topology.forwards(host));
                if is_retired { boxed(|| topology.retire(step)).await } else { boxed(|| topology.converge(gateway, step)).await }
            }
            (SupplierKind::Zone, false) => boxed(|| claimed.acquire_zone(step, state)).await,
            (SupplierKind::Tunnel, false) => boxed(|| claimed.create_tunnel(step, state)).await,
            (SupplierKind::Tunnel, true) => {
                let object = object()?;
                boxed(|| claimed.remove_tunnel(dockers.values(), object, step)).await
            }
            (SupplierKind::Account, true) => state.deactivate_account(step).await,

            // --- [SERVERS]
            (SupplierKind::HostedServer, false) => boxed(|| claimed.acquire_hosted_server(connectivity, state, step)).await,
            (SupplierKind::RestoredServer, false) => boxed(|| claimed.order_restored_server(state, step)).await,

            // --- [REMOVAL]
            (
                SupplierKind::Disk
                | SupplierKind::Snapshot
                | SupplierKind::Image
                | SupplierKind::Address
                | SupplierKind::HostedFilesystem
                | SupplierKind::MountTarget
                | SupplierKind::Zone
                | SupplierKind::HostedServer
                | SupplierKind::ArchiveServer
                | SupplierKind::ServerCopy,
                true,
            ) => {
                let (object, held) = (object()?, boxed(|| claimed.held(address, work, state)).await?);
                boxed(|| held.remove(address, object, false, state, step)).await.map(|()| Outputs::default())
            }

            // --- [OTHERS]
            (SupplierKind::Machine | SupplierKind::Cluster | SupplierKind::Detachment | SupplierKind::RestoredServer, true)
            | (SupplierKind::Retirement | SupplierKind::Account | SupplierKind::ArchiveServer | SupplierKind::ServerCopy, false) => Err(unheld()),
        }
    }
}

// --- [OBJECTS]

pub(crate) enum Held<'definition> {
    Asset(Box<AssetWork<'definition>>),
    Network(Box<Operator<'definition>>),
    Server(Arc<dyn DatabaseService>),
    Filesystem(Arc<dyn Offers>),
    MountTarget(Arc<dyn Offers>),
    Zone(Arc<dyn ZoneProvider>),
    Tunnel(Box<Tunnels>),
}

impl<'definition> Operator<'definition> {
    pub(crate) async fn held(&self, address: &Address, work: &Work, state: &Snapshot) -> Result<Held<'definition>, DeploymentError> {
        Ok(match work {
            Work::Disk(_) | Work::Snapshot(_) | Work::Image(_) | Work::Address(_) => Held::Asset(Box::new(self.asset(address, state.into()).await?)),
            Work::Network(_) => Held::Network(Box::new(self.clone())),
            Work::HostedServer(HostedServer { provider: offering, .. })
            | Work::RestoredServer(RestoredServer { offering, .. })
            | Work::ServerCopy(ServerCopy { offering, .. })
            | Work::ArchiveServer(ArchiveServer { offering, .. }) => Held::Server(self.accounts.database_account(address, offering).await?),
            Work::HostedFilesystem(_) => Held::Filesystem(self.recorded_filesystem(address, state).await?),
            Work::MountTarget(_) => Held::MountTarget(self.recorded_filesystem(address, state).await?),
            Work::Zone(zone) => Held::Zone(self.accounts.zone_provider(zone).await?.ok_or_else(|| refused(address, "is served outside the selected providers"))?),
            Work::Tunnel(_) => Held::Tunnel(Box::new(self.tunnel_client(address).await?)),
            _ => return Err(refused(address, "names nothing a supplier holds")),
        })
    }
}

impl Held<'_> {
    pub(crate) async fn remove(
        &self,
        address: &Address,
        object: &ObjectReference,
        is_adopted: bool,
        state: &Snapshot,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
    ) -> Result<(), DeploymentError> {
        match self {
            Self::Asset(asset) => asset.withdraw(object, is_adopted, step).await,
            Self::Network(operator) => operator.topology(state).withdraw(step, address, Some(object), is_adopted).await,
            Self::Server(account) => withdraw(step, &**account as &dyn Supplier<Server>, object, is_adopted).await,
            Self::Filesystem(account) => withdraw::<SharedFilesystem>(step, &**account, object, is_adopted).await,
            Self::MountTarget(account) => withdraw::<MountTarget>(step, &**account, object, is_adopted).await,
            Self::Zone(zones) => withdraw::<Zone>(step, &**zones, object, is_adopted).await,
            Self::Tunnel(tunnels) => withdraw::<zirbana_edge::Tunnel>(step, &**tunnels, object, is_adopted).await,
        }
    }
}
