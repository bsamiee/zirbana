use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use oci_spec::image::Arch;
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use zirbana::app::process::{Restart, Start, Supervision};
use zirbana::daemon::{Daemon, OUTBOX_RELAY, Scope};
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_machine::Machine;
use zirbana_placement::placement::Placement;
use zirbana_placement::selection::Role;
use zirbana_placement::services::{Hosting, Instance, InstancePlacement};
use zirbana_provisioning::graph::{DataEffect, Interruption};
use zirbana_service_manager::plan::{Action, Change, Comparison};
use zirbana_service_manager::{Manager, Observation, ProcessState, Service, ServiceError, ServiceManager, ServiceStatus};

use super::{Inventory, Reached, each};
use crate::changes::{Live, Standing, machine};
use crate::continuity::schedule;
use crate::machines::bootstrap::{Destination, destination, released};
use crate::machines::daemons::{located, manager, planned, refused, service, service_prefix};
use crate::plan::Planner;
use crate::state::Snapshot;
use crate::{DeploymentError, worker};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct Supervised {
    pub(crate) live: BTreeMap<Address, Live>,
    pub(crate) leaving: BTreeSet<Address>,
    pub(crate) failures: Vec<DeploymentError>,
    awaited: BTreeSet<Name>,
}

type Relay = Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>;

struct Host<'plan> {
    planner: &'plan Planner<'plan>,
    placement: &'plan Placement,
    state: &'plan Snapshot,
    checksums: &'plan OnceCell<Vec<u8>>,
    id: &'plan Id<{ Kind::Machine }>,
    reached: &'plan Reached,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Live {
    fn supervised(services: &ServiceManager, wanted: &Service, observed: &Observation, change: &Change) -> Result<Self, ServiceError> {
        let effects = (if matches!(change.action, Action::Restart(_)) { Interruption::Service } else { Interruption::None }, DataEffect::None);
        let Comparison { status, program, is_installed, differences } = services.compare(wanted, observed)?;
        let process = match status {
            _ if observed.offline.contains(&wanted.id.scope) => "unknown, as its manager does not run".to_owned(),
            Some(ServiceStatus { process: ProcessState::Running { .. }, .. }) => "running".to_owned(),
            Some(ServiceStatus { process: ProcessState::Ended(status), .. }) => status.to_string(),
            Some(ServiceStatus { active: Some(state), .. }) => state.to_string(),
            Some(_) | None => "not loaded".to_owned(),
        };
        let differs = differences.iter().map(ToString::to_string).collect::<BTreeSet<_>>();
        let program = program.map(hex::encode);
        Ok(match change.action {
            Action::Unchanged => Self { standing: Standing::Same, effects, shown: Value::Null },
            _ if !is_installed => Self { standing: Standing::Absent, effects, shown: json!({ "installed": program }) },
            _ => Self { standing: Standing::Differs(differs.clone()), effects, shown: json!({ "process": process, "differs": differs, "installed": program }) },
        })
    }
}

impl Supervised {
    pub(crate) fn read<'plan>(services: &ServiceManager, wanted: &[Service], observed: &Observation, changes: impl Iterator<Item = (Address, &'plan Change)>) -> Result<Self, ServiceError> {
        changes.into_iter().try_fold(Self::default(), |mut read, (address, change)| {
            match (&change.action, wanted.iter().find(|service| service.id == change.service)) {
                (Action::Overridden(paths), _) => read.failures.push(DeploymentError::from(ServiceError::Overridden { service: change.service.clone(), paths: paths.clone() }).at(address)),
                (_, Some(service)) => drop(read.live.insert(address, Live::supervised(services, service, observed, change)?)),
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
        let (relay, awaited) = self.relay(&services, &architecture, &instances).await.map_or_else(|error| (Err(error), BTreeSet::new()), |(relay, awaited)| (Ok(relay), awaited));
        let (supervised, archived) = tokio::join!(self.daemons(&services, relay), self.archive(&services, &instances));
        Ok(Supervised { awaited, ..supervised?.joined(archived?) })
    }

    async fn relay(&self, services: &ServiceManager, architecture: &Arch, instances: &[Instance]) -> Result<(Option<Relay>, BTreeSet<Name>), DeploymentError> {
        let Self { planner: Planner { operator, bound, .. }, state, id, reached, checksums, .. } = self;
        let (mut relays, record) = (worker::routes(instances, id.name())?, &state.services);
        let Some((docker, ..)) = reached.engine.as_ref().filter(|_| instances.iter().any(|instance| worker::exchanges(instance, record))) else { return Ok((None, BTreeSet::new())) };
        let awaited = relays.retain((docker, &operator.project), record, *bound).await?;
        let version = released(&services.machine, id.name(), architecture, &operator.host.engine, checksums).await?.version;
        Ok((relays.daemon(id, record, &version)?.map(|daemon| Daemon { on: (), ..daemon }), awaited))
    }

    async fn daemons(&self, services: &ServiceManager, relay: Result<Option<Relay>, DeploymentError>) -> Result<Supervised, DeploymentError> {
        let Self { planner: Planner { operator, named, bound, .. }, placement, id, .. } = self;
        let (prefix, target) = (service_prefix(&operator.project), Some(named.id.name()));
        let (relay, unread) = relay.map_or_else(|error| (None, Some(error)), |relay| (relay, None));
        let here = placement.resources.daemons.iter().filter(|daemon| daemon.on == **id).cloned().map(|daemon| Daemon { on: (), ..daemon });
        let here = located(&services.machine, Manager::Systemd.default_path().as_ref(), here.chain(relay).collect(), target, *bound).await?;
        let wanted = here.iter().map(|daemon| service(&prefix, daemon, &services.home, &operator.host.root)).collect::<Vec<_>>();
        let (observed, plan) = planned(services, &prefix, &wanted).await.map_err(|failures| refused(failures, &prefix, target))?;
        let relayed = machine(id.name(), Some(Segment::Daemon(literal!(Name, OUTBOX_RELAY))));
        let address = |change: &Change| match change.service.name.strip_prefix(&prefix)?.parse().map(Segment::Daemon).ok()? {
            Segment::Daemon(name) if name.as_ref() == OUTBOX_RELAY => unread.is_none().then(|| relayed.clone()),
            daemon => Some(daemon.into()),
        };
        let read = plan.stages().flatten().filter_map(|change| Some((address(change)?, change)));
        let supervised = Supervised::read(services, &wanted, &observed, read)?;
        Ok(unread.into_iter().map(|error| self.unread(&relayed, error)).fold(supervised, Supervised::joined))
    }

    fn unread(&self, address: &Address, error: DeploymentError) -> Supervised {
        let is_new = |instance: &Instance<InstancePlacement>| instance.placed.machine() == Some(self.id) && self.state.services.stored(instance.name()).is_err();
        if self.placement.resources.instances.iter().any(is_new) {
            Supervised { live: BTreeMap::from([(address.clone(), Live::unread("it depends on a server of this change"))]), ..Supervised::default() }
        } else {
            Supervised { failures: vec![error.at(address.clone())], ..Supervised::default() }
        }
    }

    async fn archive(&self, services: &ServiceManager, instances: &[Instance]) -> Result<Supervised, DeploymentError> {
        let Self { planner: Planner { operator, named, .. }, state, id, .. } = self;
        let (archive, project) = (machine(id.name(), Some(Segment::Daemon(literal!(Name, schedule::TIMER)))), &operator.project);
        let wanted = schedule::service(&operator.document.backend, named, instances, &state.services, &operator.held.names);
        let wanted = match wanted {
            Ok(wanted) => wanted,
            Err(error) => return Ok(self.unread(&archive, error)),
        };
        let (observed, plan) = planned(services, &schedule::name(project), wanted.as_slice()).await?;
        Ok(Supervised::read(services, wanted.as_slice(), &observed, plan.stages().flatten().map(|change| (archive.clone(), change)))?)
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
            let Some(Supervised { live, leaving, failures, awaited }) = self.settle(machine(&name, Some(Segment::Daemons)), supervised) else { continue };
            self.live.extend(live);
            self.failures.extend(failures);
            self.awaited.extend(awaited);
            self.leaving.extend(leaving.into_iter().map(|address| (address, name.clone())));
        }
    }
}
