use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::{Either, Itertools};
use oci_spec::image::Arch;
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use zirbana::daemon::{BACKUP, BACKUP_PRUNE, COLLECTOR, Daemon, LIVENESS, MONITOR, OUTBOX_RELAY};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::{literal, names::Name};
use zirbana_machine::{Machine, commands::Privilege};
use zirbana_placement::services::{Hosting, Instance, InstancePlacement};
use zirbana_placement::{placement::Placement, selection::Role};
use zirbana_provisioning::graph::{DataEffect, Interruption};
use zirbana_provisioning::record::Record;
use zirbana_service_manager::plan::{Action, Change, Comparison, Difference};
use zirbana_service_manager::supervision::Start;
use zirbana_service_manager::{Manager, Observation, ProcessState, Service, ServiceError, ServiceManager, ServiceStatus};

use super::{Inventory, Reached, each};
use crate::changes::{ObservedState, ResourceObservation, machine_address};
use crate::continuity::schedule;
use crate::drift::{Field, Reading};
use crate::ingress::liveness;
use crate::machines::bootstrap::{Destination, Release, destination};
use crate::machines::daemons::{UNIT, configured, located, manager, planned, refused, service, service_prefix};
use crate::monitoring;
use crate::observation::collection;
use crate::values::{Values, daemon_deferred};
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
    fn supervised(services: &ServiceManager, wanted: &Service, observed: &Observation, change: &Change, held: Option<&Record<Address>>) -> Result<Self, ServiceError> {
        let Comparison { status, program, is_installed, differences, settings } = services.compare(wanted, observed)?;
        let is_interrupted = differences.contains(&Difference::Interrupted);
        let effects = (if is_interrupted || change.stop || matches!(change.action, Action::Restart(_)) { Interruption::Service } else { Interruption::None }, DataEffect::None);
        let process = match &status {
            _ if observed.offline.contains(&wanted.id.scope) => "unknown, as no manager reads its unit".to_owned(),
            Some(ServiceStatus { process: ProcessState::Running { .. }, .. }) => "running".to_owned(),
            Some(ServiceStatus { process: ProcessState::Ended(status), .. }) => status.to_string(),
            Some(ServiceStatus { active: Some(state), .. }) => state.to_string(),
            Some(_) | None => "not loaded".to_owned(),
        };
        let differs = differences.iter().map(ToString::to_string).collect::<BTreeSet<_>>();
        let program = program.map(hex::encode);
        let unit = held.and_then(|held| held.outputs()?.values.get(UNIT)?.as_object());
        let recorded = |name: &str| unit.map_or(Reading::Unknown, |unit| unit.get(name).cloned().into());
        let field = |difference: Difference, declared: Value, live: Option<Value>| {
            let name = difference.to_string();
            differences.contains(&difference).then(|| Field::compared(&name, [declared.into(), recorded(&name), live.into()])).flatten()
        };
        let removed = unit.into_iter().flatten().filter(|(key, entries)| entries.is_array() && !settings.contains_key(*key)).map(|(key, entries)| Field {
            name: key.clone(),
            declared: Reading::Absent,
            recorded: entries.clone().into(),
            observed: Reading::Absent,
        });
        let settings = settings.iter().filter_map(|(setting, [declared, live])| {
            let shown = |entries: &Option<Vec<String>>| entries.as_ref().map(|entries| json!(entries)).into();
            Field::compared(setting, [shown(declared), recorded(setting), shown(live)])
        });
        let uploaded = wanted.upload.as_ref().and_then(|source| observed.digests.get(source)).and_then(|digest| {
            let baseline = held.and_then(|held| held.standing.as_ref()?.work.get("digest")).filter(|value| !value.is_null());
            Field::compared(Difference::Program.to_string(), [
                json!(hex::encode(digest)).into(),
                baseline.map_or(Reading::Unknown, |value| value.clone().into()),
                program.as_ref().map(|value| json!(value)).into(),
            ])
        });
        let details = [
            uploaded,
            field(Difference::Process, json!(if wanted.stopped { "stopped" } else { "running" }), Some(json!(&process))),
            field(Difference::Enablement, json!(wanted.start != Start::Manual), status.as_ref().and_then(|status| status.enabled).map(|enabled| json!(enabled))),
            field(Difference::Loaded, json!(true), Some(json!(false))),
            field(Difference::Interrupted, json!(false), Some(json!(true))),
        ];
        let evidence = settings.chain(removed).chain(details.into_iter().flatten()).collect();
        Ok(match change.action {
            Action::Unchanged if !is_interrupted => Self { status: ObservedState::Same, effects, shown: Value::Null, evidence },
            _ if !is_installed => Self { status: ObservedState::Absent, effects, shown: json!({ "installed": program }), evidence },
            _ => Self { status: ObservedState::Differs(differs.clone()), effects, shown: json!({ "process": process, "differs": differs, "installed": program }), evidence },
        })
    }
}

impl Supervised {
    pub(crate) fn read<'plan>(
        services: &ServiceManager,
        wanted: &[Service],
        observed: &Observation,
        state: &Snapshot,
        changes: impl Iterator<Item = (Address, &'plan Change)>,
    ) -> Result<Self, ServiceError> {
        changes.into_iter().try_fold(Self::default(), |mut read, (address, change)| {
            match (&change.action, wanted.iter().find(|service| service.id == change.service)) {
                (Action::Overridden(paths), _) => read.failures.push(DeploymentError::from(ServiceError::Overridden { service: change.service.clone(), paths: paths.clone() }).at(address)),
                (_, Some(service)) => {
                    let live = ResourceObservation::supervised(services, service, observed, change, state.record(&address))?;
                    read.live.insert(address, live);
                }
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
        let archive = schedule::service(&self.planner.operator, self.planner.named, &instances, schedule::volumes(placement, id), self.state);
        let prune = schedule::deletion_service(&self.planner.operator, self.planner.named, placement, id, self.state);
        let liveness = OptionFuture::from(liveness::required(placement, id).then(async || {
            let operator = &self.planner.operator;
            let version = Release::remote(&services.machine, id.name(), &architecture, &operator.host.engine, self.checksums).await?.version;
            let declared = liveness::daemon(project, &version)?;
            Ok(service(&service_prefix(project), &declared, &services.home, &operator.host.root))
        }))
        .await
        .transpose();
        let collector = OptionFuture::from(collection::requested(self.planner.named).then(async || {
            let operator = &self.planner.operator;
            let path = worker::settings_path(project, COLLECTOR);
            let (version, settings) = tokio::join!(Release::remote(&services.machine, id.name(), &architecture, &operator.host.engine, self.checksums), services.machine.read(&path, Privilege::Root),);
            let version = version?;
            let revision = settings?.as_deref().map_or_else(String::new, worker::settings_revision);
            collection::unit(project, &version.version, revision)
        }))
        .await
        .transpose();
        let gateway = crate::ingress::owner(placement, self.state)?;
        let monitor = OptionFuture::from(monitoring::needed(self.planner.named, id, gateway.as_ref()).then(async || {
            let operator = &self.planner.operator;
            let version = Release::remote(&services.machine, id.name(), &architecture, &operator.host.engine, self.checksums).await?.version;
            monitoring::unit(operator, self.planner.named, id, placement, gateway.as_ref(), &version).await.map(|unit| unit.map(|unit| unit.service))
        }))
        .await
        .transpose()
        .map(Option::flatten);
        let duties = [
            (literal!(Name, OUTBOX_RELAY), relay),
            (literal!(Name, BACKUP), archive),
            (literal!(Name, BACKUP_PRUNE), prune),
            (literal!(Name, LIVENESS), liveness),
            (literal!(Name, COLLECTOR), collector),
            (literal!(Name, MONITOR), monitor),
        ];
        Ok(Supervised { awaited, ..self.daemons(&services, duties).await? })
    }

    async fn relay(&self, services: &ServiceManager, architecture: &Arch, instances: &[Instance], awaited: &BTreeSet<Name>) -> Result<Option<Service>, DeploymentError> {
        let Self { planner: Planner { operator, bound, .. }, state, id, reached, checksums, .. } = self;
        let (mut relays, record) = (worker::Relays::new(instances), &state.services);
        let Some((docker, ..)) = reached.engine.as_ref().filter(|_| instances.iter().any(|instance| worker::uses_messaging(instance, record))) else { return Ok(None) };
        let restoring = crate::continuity::lost_machine::databases_awaiting(state)?;
        relays.retain((docker, &operator.project), (record, &restoring), awaited.clone(), *bound).await?;
        let version = Release::remote(&services.machine, id.name(), architecture, &operator.host.engine, checksums).await?.version;
        Ok(relays.daemon(record, &version)?.map(|daemon| service(&service_prefix(&operator.project), &daemon, &services.home, &operator.host.root)))
    }

    async fn daemons(&self, services: &ServiceManager, duties: impl IntoIterator<Item = (Name, Result<Option<Service>, DeploymentError>)>) -> Result<Supervised, DeploymentError> {
        let Self { planner: Planner { operator, named, bound, .. }, placement, id, .. } = self;
        let (prefix, target) = (service_prefix(&operator.project), Some(named.id.name()));
        let (duties, unread): (Vec<_>, Vec<_>) = duties.into_iter().partition_map(|(name, duty)| duty.map_or_else(|error| Either::Right((name, error)), Either::Left));
        let here = placement.resources.daemons.iter().filter(|daemon| daemon.on == **id).cloned().map(|daemon| Daemon { on: (), ..daemon });
        let here = located(&services.machine, Manager::Systemd.default_path().as_ref(), here.collect(), target, *bound).await?;
        let values = Values { document: operator.document, environment: Some(named), secrets: &operator.held.names };
        let pending = here.iter().filter(|daemon| daemon_deferred(daemon)).map(|daemon| Address::from(&daemon.id)).collect::<BTreeSet<_>>();
        let (wanted, unfilled) = configured(&prefix, &here, &services.home, &operator.host.root, values, |_| true);
        let wanted = wanted.into_iter().chain(duties.into_iter().flatten()).collect::<Vec<_>>();
        let (observed, plan) = planned(services, &prefix, &wanted).await.map_err(|failures| refused(failures, &prefix, target))?;
        let duty = |name: &Name| machine_address(id.name(), Some(Segment::Daemon(name.clone())));
        let address = |change: &Change| {
            let name = change.service.name.strip_prefix(&prefix)?.parse::<Name>().ok()?;
            match name.as_ref() {
                BACKUP | BACKUP_PRUNE | COLLECTOR | LIVENESS | MONITOR | OUTBOX_RELAY => unread.iter().all(|(held, _)| *held != name).then(|| duty(&name)),
                _ => Some(Segment::Daemon(name).into()),
            }
        };
        let read = plan.stages().flatten().filter_map(|change| Some((address(change)?, change))).filter(|(address, _)| !pending.contains(address));
        let mut supervised = Supervised::read(services, &wanted, &observed, self.state, read)?;
        supervised.failures.extend(unfilled.into_iter().map(|(owner, error)| error.at(owner)));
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
        planner.is_whole()
            || liveness::required(placement, id)
            || resources.daemons.iter().any(|daemon| daemon.on == *id && is_included(&(&daemon.id).into()))
            || resources.instances.iter().any(serves)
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
