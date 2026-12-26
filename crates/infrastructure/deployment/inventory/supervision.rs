use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::{Either, Itertools};
use oci_spec::image::Arch;
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use zirbana::daemon::{BACKUP, Daemon, OUTBOX_RELAY};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::{literal, names::Name};
use zirbana_machine::Machine;
use zirbana_placement::services::{Hosting, Instance, InstancePlacement};
use zirbana_placement::{placement::Placement, selection::Role};
use zirbana_provisioning::graph::{DataEffect, Interruption};
use zirbana_service_manager::plan::{Action, Change, Comparison, Difference};
use zirbana_service_manager::{Manager, Observation, ProcessState, Service, ServiceError, ServiceManager, ServiceStatus};

use super::{Inventory, Reached, each};
use crate::changes::{ObservedState, ResourceObservation, machine_address};
use crate::continuity::schedule;
use crate::machines::bootstrap::{Destination, Release, destination};
use crate::machines::daemons::{located, manager, planned, refused, service, service_prefix};
use crate::{DeploymentError, plan::Planner, state::Snapshot, worker};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct Supervised {
    pub(crate) live: BTreeMap<Address, ResourceObservation>,
    pub(crate) leaving: BTreeSet<Address>,
    pub(crate) failures: Vec<DeploymentError>,
    awaited: BTreeSet<Name>,
}

struct Host<'plan> {
    planner: &'plan Planner<'plan>,
    placement: &'plan Placement,
    state: &'plan Snapshot,
    checksums: &'plan OnceCell<Vec<u8>>,
    id: &'plan Id<{ Kind::Machine }>,
    reached: &'plan Reached,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ResourceObservation {
    fn supervised(services: &ServiceManager, wanted: &Service, observed: &Observation, change: &Change) -> Result<Self, ServiceError> {
        let Comparison { status, program, is_installed, differences } = services.compare(wanted, observed)?;
        let is_interrupted = differences.contains(&Difference::Interrupted);
        let effects = (if is_interrupted || matches!(change.action, Action::Restart(_)) { Interruption::Service } else { Interruption::None }, DataEffect::None);
        let process = match status {
            _ if observed.offline.contains(&wanted.id.scope) => "unknown, as no manager reads its unit".to_owned(),
            Some(ServiceStatus { process: ProcessState::Running { .. }, .. }) => "running".to_owned(),
            Some(ServiceStatus { process: ProcessState::Ended(status), .. }) => status.to_string(),
            Some(ServiceStatus { active: Some(state), .. }) => state.to_string(),
            Some(_) | None => "not loaded".to_owned(),
        };
        let differs = differences.iter().map(ToString::to_string).collect::<BTreeSet<_>>();
        let program = program.map(hex::encode);
        Ok(match change.action {
            Action::Unchanged if !is_interrupted => Self { status: ObservedState::Same, effects, shown: Value::Null },
            _ if !is_installed => Self { status: ObservedState::Absent, effects, shown: json!({ "installed": program }) },
            _ => Self { status: ObservedState::Differs(differs.clone()), effects, shown: json!({ "process": process, "differs": differs, "installed": program }) },
        })
    }
}

impl Supervised {
    pub(crate) fn read<'plan>(services: &ServiceManager, wanted: &[Service], observed: &Observation, changes: impl Iterator<Item = (Address, &'plan Change)>) -> Result<Self, ServiceError> {
        changes.into_iter().try_fold(Self::default(), |mut read, (address, change)| {
            match (&change.action, wanted.iter().find(|service| service.id == change.service)) {
                (Action::Overridden(paths), _) => read.failures.push(DeploymentError::from(ServiceError::Overridden { service: change.service.clone(), paths: paths.clone() }).at(address)),
                (_, Some(service)) => drop(read.live.insert(address, ResourceObservation::supervised(services, service, observed, change)?)),
                (_, None) => _ = read.leaving.insert(address),
            }
            Ok(read)
        })
    }

    fn joined(mut self, other: Self) -> Self {
        self.live.extend(other.live);
        self.leaving.extend(other.leaving);
        self.failures.extend(other.failures);
        self.awaited.extend(other.awaited);
        self
    }
}

impl Host<'_> {
    async fn read(&self) -> Result<Supervised, DeploymentError> {
        let Self { placement, id, reached, .. } = self;
        let machine = Machine::from(reached.connection.clone());
        let Destination { home, architecture } = destination(&machine, id.name()).await?;
        let (services, here) = (manager(machine, &home), placement.resources.instances.iter());
        let here = here.filter_map(|instance| match &instance.placed.hosting {
            Hosting::Machine { engine, on } if on == *id => Some(Instance { placed: *engine, ..instance.clone() }),
            _ => None,
        });
        let instances = here.collect::<Vec<_>>();
        let project = &self.planner.operator.project;
        let asking = reached.engine.as_ref().map(|(docker, ..)| worker::awaited((docker, project), instances.iter().map(Instance::name), &self.state.services, self.planner.bound));
        let awaited = OptionFuture::from(asking).await.transpose()?.unwrap_or_default();
        let relay = self.relay(&services, &architecture, &instances, &awaited).await;
        let archive = schedule::service(&self.planner.operator, self.planner.named, &instances, &self.state.services);
        Ok(Supervised { awaited, ..self.daemons(&services, [(literal!(Name, OUTBOX_RELAY), relay), (literal!(Name, BACKUP), archive)]).await? })
    }

    async fn relay(&self, services: &ServiceManager, architecture: &Arch, instances: &[Instance], awaited: &BTreeSet<Name>) -> Result<Option<Service>, DeploymentError> {
        let Self { planner: Planner { operator, bound, .. }, state, id, reached, checksums, .. } = self;
        let (mut relays, record) = (worker::Relays::new(instances), &state.services);
        let Some((docker, ..)) = reached.engine.as_ref().filter(|_| instances.iter().any(|instance| worker::uses_messaging(instance, record))) else { return Ok(None) };
        relays.retain((docker, &operator.project), record, awaited.clone(), *bound).await?;
        let version = Release::remote(&services.machine, id.name(), architecture, &operator.host.engine, checksums).await?.version;
        Ok(relays.daemon(record, &version)?.map(|daemon| service(&service_prefix(&operator.project), &daemon, &services.home, &operator.host.root)))
    }

    async fn daemons(&self, services: &ServiceManager, duties: [(Name, Result<Option<Service>, DeploymentError>); 2]) -> Result<Supervised, DeploymentError> {
        let Self { planner: Planner { operator, named, bound, .. }, placement, id, .. } = self;
        let (prefix, target) = (service_prefix(&operator.project), Some(named.id.name()));
        let (duties, unread): (Vec<_>, Vec<_>) = duties.into_iter().partition_map(|(name, duty)| duty.map_or_else(|error| Either::Right((name, error)), Either::Left));
        let here = placement.resources.daemons.iter().filter(|daemon| daemon.on == **id).cloned().map(|daemon| Daemon { on: (), ..daemon });
        let here = located(&services.machine, Manager::Systemd.default_path().as_ref(), here.collect(), target, *bound).await?;
        let wanted = here.iter().map(|daemon| service(&prefix, daemon, &services.home, &operator.host.root)).chain(duties.into_iter().flatten()).collect::<Vec<_>>();
        let (observed, plan) = planned(services, &prefix, &wanted).await.map_err(|failures| refused(failures, &prefix, target))?;
        let duty = |name: &Name| machine_address(id.name(), Some(Segment::Daemon(name.clone())));
        let address = |change: &Change| {
            let name = change.service.name.strip_prefix(&prefix)?.parse::<Name>().ok()?;
            match name.as_ref() {
                BACKUP | OUTBOX_RELAY => unread.iter().all(|(held, _)| *held != name).then(|| duty(&name)),
                _ => Some(Segment::Daemon(name).into()),
            }
        };
        let read = plan.stages().flatten().filter_map(|change| Some((address(change)?, change)));
        let supervised = Supervised::read(services, &wanted, &observed, read)?;
        Ok(unread.into_iter().map(|(name, error)| self.unread(&duty(&name), error)).fold(supervised, Supervised::joined))
    }

    fn unread(&self, address: &Address, error: DeploymentError) -> Supervised {
        let is_new = |instance: &Instance<InstancePlacement>| instance.placed.machine() == Some(self.id) && self.state.services.stored(instance.name()).is_err();
        if self.placement.resources.instances.iter().any(is_new) {
            Supervised { live: BTreeMap::from([(address.clone(), ResourceObservation::unread("it depends on a server of this change"))]), ..Supervised::default() }
        } else {
            Supervised { failures: vec![error.at(address.clone())], ..Supervised::default() }
        }
    }
}

pub(crate) async fn supervised(planner: &Planner<'_>, placement: &Placement, machines: &BTreeMap<Name, Reached>, state: &Snapshot) -> Vec<(Name, Result<Supervised, DeploymentError>)> {
    let (checksums, resources) = (&OnceCell::new(), &placement.resources);
    let is_included = |address: &Address| placement.selection.role(address) == Some(Role::Included);
    let supervises = |id: &Id<{ Kind::Machine }>| {
        let serves = |instance: &Instance<InstancePlacement>| instance.placed.machine() == Some(id) && instance.shares.iter().any(|share| is_included(&share.owner));
        planner.is_whole() || resources.daemons.iter().any(|daemon| daemon.on == *id && is_included(&(&daemon.id).into())) || resources.instances.iter().any(serves)
    };
    let hosts = planner.named.machines.iter().map(|machine| &machine.id).filter(|id| supervises(id)).filter_map(|id| Some((id, machines.get(id.name())?)));
    each(hosts, planner.bound, async |(id, reached)| (id.name().clone(), Box::pin(Host { planner, placement, state, checksums, id, reached }.read()).await)).await
}

impl Inventory {
    pub(crate) fn supervise(&mut self, read: Vec<(Name, Result<Supervised, DeploymentError>)>) {
        for (name, supervised) in read {
            let Some(Supervised { live, leaving, failures, awaited }) = self.settle(machine_address(&name, Some(Segment::Daemons)), supervised) else { continue };
            self.live.extend(live);
            self.failures.extend(failures);
            self.awaited.extend(awaited);
            self.leaving.extend(leaving.into_iter().map(|address| (address, name.clone())));
        }
    }
}
