use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::{Either, Itertools};
use oci_spec::image::Arch;
use serde_json::{Value, json};
use zirbana::daemon::{BACKUP, BACKUP_PRUNE, BACKUP_SANITIZED, COLLECTOR, LIVENESS, MONITOR, OUTBOX_RELAY};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::{literal, names::Name};
use zirbana_machine::{Machine, commands::Privilege};
use zirbana_placement::placement::Placement;
use zirbana_placement::services::{Hosting, Instance, ServicePlacement};
use zirbana_provisioning::graph::{DataEffect, Interruption};
use zirbana_provisioning::record::Record;
use zirbana_service_manager::plan::{Action, Change, Comparison, Difference};
use zirbana_service_manager::{Activation, Manager, Observation, ProcessState, Service, ServiceError, ServiceManager, ServiceStatus};

use super::{Inventory, Reached, each};
use crate::DeploymentError;
use crate::changes::comparison::{Field, Reading, private_readings};
use crate::changes::{ObservedState, ResourceObservation, machine_address, overlay};
use crate::continuity::schedule;
use crate::definition::values::Values;
use crate::machines::bootstrap::Destination;
use crate::machines::daemons::{Activity, Registered, configured, located, manager, planned, refused, related, service, service_prefix, unresolved};
use crate::network::ingress::liveness;
use crate::observation::{collection, monitoring};
use crate::plan::Planner;
use crate::state::Snapshot;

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
    id: &'plan Id<{ Kind::Machine }>,
    reached: &'plan Reached,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATIONS]

impl ResourceObservation {
    fn supervised(
        service: &Service,
        observed: &Observation,
        change: &Change,
        held: Option<&Record<Address>>,
        comparison: &Comparison,
        pending: &BTreeSet<Difference>,
    ) -> Result<Self, DeploymentError> {
        let Comparison { status, enabled, program, is_installed, differences, settings, variables } = comparison;
        let registered = Registered::read(held.and_then(Record::outputs))?;
        let (registered, is_offline) = (registered.as_ref(), observed.offline.contains(&service.id.scope));

        // --- [SETTINGS]

        let unit = joined(settings, registered.map(|unit| &unit.settings)).filter_map(|(name, [declared, recorded, live])| {
            let shown = |entries: Option<&Vec<String>>| entries.map(|entries| json!(entries)).into();
            Field::compared(name, [shown(declared), registered.map_or(Reading::Unknown, |_| shown(recorded)), shown(live)])
        });
        let environment = joined(variables, registered.map(|unit| &unit.variables)).filter_map(|(name, [declared, recorded, live])| {
            let difference = Difference::Variable(name.clone());
            let is_pending = pending.contains(&difference);
            let missing = registered.map_or(Reading::Unknown, |_| Reading::Absent);
            let [declared, recorded, live] = private_readings(declared.filter(|_| !is_pending), recorded, missing, live, Reading::Absent);
            Field::compared(difference.to_string(), [if is_pending { Reading::Unknown } else { declared }, recorded, live])
        });
        let program = program.map(hex::encode);
        let uploaded = service.upload.as_ref().and_then(|source| observed.digests.get(source)).and_then(|digest| {
            let baseline = held.and_then(|held| held.current.as_ref()?.work.get("digest")).filter(|value| !value.is_null());
            Field::compared(Difference::Program.to_string(), [
                json!(hex::encode(digest)).into(),
                baseline.map_or(Reading::Unknown, |value| value.clone().into()),
                program.as_ref().map(|value| json!(value)).into(),
            ])
        });

        // --- [STATE]

        let process = match status {
            _ if is_offline => "unknown, as no manager reads its unit".to_owned(),
            Some(ServiceStatus { process: ProcessState::Running { .. }, .. }) => "running".to_owned(),
            Some(ServiceStatus { process: ProcessState::Ended(ended), .. }) => ended.to_string(),
            Some(ServiceStatus { active: Some(state), .. }) => state.to_string(),
            Some(_) | None => "not loaded".to_owned(),
        };
        let (expected, former) = (Activity::expected(service), registered.and_then(|unit| unit.process));
        let is_stopped = [expected, former].contains(&Some(Activity::Stopped)) && !status.as_ref().is_some_and(ServiceStatus::needs_stop);
        let activity = match status {
            _ if is_offline => Reading::Unknown,
            _ if is_stopped => json!(Activity::Stopped).into(),
            Some(status) if status.is_active() || status.finished && service.schedule.is_none() => json!(Activity::Running).into(),
            Some(_) | None => json!(process).into(),
        };
        let [declared, recorded] = [expected, former].map(|activity| activity.map_or(Reading::Unknown, |activity| json!(activity).into()));
        let flag = |difference: Difference, declared: bool, recorded: Option<bool>, live: bool| {
            Field::compared(difference.to_string(), [Some(declared), recorded, Some(live)].map(|value| value.map_or(Reading::Unknown, |value| Value::Bool(value).into())))
        };
        let mismatch = |difference: Difference, declared: bool| differences.contains(&difference).then(|| flag(difference, declared, registered.map(|_| declared), !declared)).flatten();
        let state = [
            enabled.and_then(|live| flag(Difference::Enablement, service.start == Activation::Automatic, registered.map(|unit| unit.enabled), live)),
            Field::compared(Difference::Process.to_string(), [declared, recorded, activity]),
            mismatch(Difference::Loaded, true),
            mismatch(Difference::Interrupted, false),
        ];

        // --- [EVIDENCE]

        let evidence = unit.chain(environment).chain(uploaded).chain(state.into_iter().flatten()).collect::<Vec<_>>();
        let drifted = evidence.iter().filter(|field| field.is_drifted()).map(|field| field.name.clone());
        let differs = differences.difference(pending).map(ToString::to_string).chain(drifted).collect::<BTreeSet<_>>();
        let is_interrupted = matches!(change.action, Action::Restart | Action::Stop) || differences.contains(&Difference::Interrupted);
        let effects = (if is_interrupted { Interruption::Service } else { Interruption::None }, DataEffect::None);
        let shared = change.files.iter().filter(|(_, file)| file.needs.is_some() && !file.readers.is_empty());
        let readers = shared.map(|(path, file)| (path.display().to_string(), file.readers.iter().map(|reader| &reader.name).collect_vec())).collect::<BTreeMap<_, _>>();
        let readers = readers.first_key_value().map_or(Value::Null, |_| json!({ "readers": readers }));
        let (verdict, shown) = match change.action {
            _ if !is_installed => (ObservedState::Absent, json!({ "installed": program })),
            Action::Unchanged if differs.is_empty() && pending.is_empty() => (ObservedState::Same, Value::Null),
            _ => {
                let shown = overlay(json!({ "process": process, "differs": differs, "installed": program }), readers);
                (ObservedState::Differs(differs), shown)
            }
        };
        Ok(Self { status: verdict, effects, shown, evidence })
    }
}

fn joined<'compared, T>(
    compared: &'compared BTreeMap<String, [Option<T>; 2]>,
    recorded: Option<&'compared BTreeMap<String, T>>,
) -> impl Iterator<Item = (&'compared String, [Option<&'compared T>; 3])> {
    let names = compared.keys().chain(recorded.into_iter().flat_map(BTreeMap::keys)).collect::<BTreeSet<_>>();
    names.into_iter().map(move |name| {
        let [declared, live] = compared.get(name).map_or([None, None], |pair| pair.each_ref().map(Option::as_ref));
        (name, [declared, recorded.and_then(|held| held.get(name)), live])
    })
}

impl Supervised {
    pub(crate) fn read<'plan>(
        wanted: &[Service],
        observed: &Observation,
        state: &Snapshot,
        pending: &BTreeMap<Address, BTreeSet<Difference>>,
        changes: impl Iterator<Item = (Address, &'plan Change)>,
    ) -> Self {
        let wanted = wanted.iter().map(|service| (&service.id, service)).collect::<BTreeMap<_, _>>();
        let (live, absent): (_, Vec<_>) = changes.partition_map(|(address, change)| match (&change.action, wanted.get(&change.service).zip(change.comparison.as_ref())) {
            (Action::Overridden(paths), _) => {
                let error = ServiceError::Overridden { service: change.service.clone(), paths: paths.clone() };
                Either::Right(Err(DeploymentError::from(error).at(address)))
            }
            (_, Some((service, comparison))) => match ResourceObservation::supervised(service, observed, change, state.record(&address), comparison, pending.get(&address).unwrap_or(&BTreeSet::new()))
            {
                Ok(reading) => Either::Left((address, reading)),
                Err(error) => Either::Right(Err(error.at(address))),
            },
            (_, None) => Either::Right(Ok(address)),
        });
        let (leaving, failures) = absent.into_iter().partition_result();
        Self { live, leaving, failures, ..Self::default() }
    }
}

// --- [MACHINES]

impl Host<'_> {
    async fn read(&self) -> Result<Supervised, DeploymentError> {
        let Self { placement, id, reached, .. } = self;
        let machine = Machine::from(reached.connection.clone());
        let Destination { home, architecture } = Destination::read(&machine, id.name()).await?;
        let services = manager(machine, &home);
        let project = &self.planner.operator.project;
        let hosted = self.planner.serves(placement, id.name()).then(async || {
            let here = placement.resources.instances.iter().filter_map(|instance| match &instance.placed.hosting {
                Hosting::Machine { engine, on } if on == *id => Some(Instance { placed: *engine, ..instance.clone() }),
                _ => None,
            });
            let instances = here.collect::<Vec<_>>();
            let asking = reached
                .engine
                .as_ref()
                .map(|(docker, ..)| crate::services::postgres::queues::relays::awaited((docker, project), instances.iter().map(Instance::name), &self.state.services, self.planner.bound));
            let (awaited, relay) = match OptionFuture::from(asking).await {
                Some(Ok(awaited)) => {
                    let relay = self.relay(&services, &architecture, &instances, &awaited).await;
                    (awaited, relay)
                }
                Some(Err(error)) => (BTreeSet::new(), Err(error)),
                None => (BTreeSet::new(), Ok(None)),
            };
            let archive = schedule::service(&self.planner.operator, self.planner.named, &instances, schedule::volumes(placement, id), self.state);
            let sanitized = schedule::sanitized_service(&self.planner.operator, self.planner.named, &instances, self.state).await;
            let prune = schedule::deletion_service(&self.planner.operator, self.planner.named, placement, id, self.state);
            let duties = [(literal!(Name, OUTBOX_RELAY), relay), (literal!(Name, BACKUP), archive), (literal!(Name, BACKUP_SANITIZED), sanitized), (literal!(Name, BACKUP_PRUNE), prune)];
            (awaited, duties)
        });
        let (awaited, hosted) = OptionFuture::from(hosted).await.unzip();
        let liveness = OptionFuture::from(liveness::required(placement, id).then(async || {
            let operator = &self.planner.operator;
            let version = operator.host.engine.release(&services.machine, id.name(), &architecture).await?.version;
            let declared = liveness::daemon(project, &version)?;
            Ok(service(&service_prefix(project), &declared, &services.home, &operator.host.root))
        }))
        .await
        .transpose();
        let collector = OptionFuture::from(collection::requested(self.planner.named).then(async || {
            let operator = &self.planner.operator;
            let path = crate::machines::daemons::settings_path(project, COLLECTOR);
            let (release, settings) = tokio::join!(operator.host.engine.release(&services.machine, id.name(), &architecture), services.machine.read(&path, Privilege::Root),);
            let revision = settings?.as_deref().map_or_else(String::new, crate::machines::daemons::settings_revision);
            collection::unit(project, &release?.version, revision)
        }))
        .await
        .transpose();
        let gateway = crate::network::ingress::owner(placement, self.state)?;
        let monitor = OptionFuture::from(monitoring::needed(self.planner.named, id, gateway.as_ref()).then(async || {
            let operator = &self.planner.operator;
            let version = operator.host.engine.release(&services.machine, id.name(), &architecture).await?.version;
            monitoring::unit(operator, self.planner.named, id, placement, gateway.as_ref(), &version).await.map(|unit| unit.map(|unit| unit.service))
        }))
        .await
        .transpose()
        .map(Option::flatten);
        let duties = [(literal!(Name, LIVENESS), liveness), (literal!(Name, COLLECTOR), collector), (literal!(Name, MONITOR), monitor)];
        Ok(Supervised { awaited: awaited.unwrap_or_default(), ..self.daemons(&services, hosted.into_iter().flatten().chain(duties)).await? })
    }

    async fn relay(&self, services: &ServiceManager, architecture: &Arch, instances: &[Instance], awaited: &BTreeSet<Name>) -> Result<Option<Service>, DeploymentError> {
        let Self { planner: Planner { operator, bound, .. }, state, id, reached, .. } = self;
        let (mut relays, record) = (crate::services::postgres::queues::relays::Relays::new(instances), &state.services);
        let Some((docker, ..)) = reached.engine.as_ref().filter(|_| instances.iter().any(|instance| crate::services::postgres::queues::relays::uses_messaging(instance, record))) else {
            return Ok(None);
        };
        let restoring = crate::continuity::lost_machine::databases_awaiting(state)?;
        relays.retain((docker, &operator.project), (record, &restoring), awaited.clone(), *bound).await?;
        let version = operator.host.engine.release(&services.machine, id.name(), architecture).await?.version;
        Ok(relays.daemon(record, &version)?.map(|daemon| service(&service_prefix(&operator.project), &daemon, &services.home, &operator.host.root)))
    }

    async fn daemons(&self, services: &ServiceManager, duties: impl IntoIterator<Item = (Name, Result<Option<Service>, DeploymentError>)>) -> Result<Supervised, DeploymentError> {
        let Self { planner: Planner { operator, named, bound, .. }, placement, id, .. } = self;
        let (prefix, target) = (service_prefix(&operator.project), Some(named.id.name()));
        let (duties, unread): (Vec<_>, BTreeMap<_, _>) = duties.into_iter().partition_map(|(name, duty)| duty.map_or_else(|error| Either::Right((name, error)), Either::Left));
        let whole = self.planner.is_whole();
        let includes = |address: &Address| self.planner.includes(placement, address);
        let here = related(&placement.resources.daemons, id, includes);
        let mut programs = located(&services.machine, Manager::Systemd.default_path().as_ref(), here, target, *bound).await?;
        let values = Values { document: operator.document, environment: Some(named), secrets: &operator.held.names };
        let (wanted, unfilled) = configured(&prefix, &programs.daemons, &services.home, &operator.host.root, values, |owner| includes(owner) && !programs.failures.contains_key(owner));
        programs.failures.extend(unfilled);
        let wanted = wanted.into_iter().chain(duties.into_iter().flatten()).collect::<Vec<_>>();
        let (observed, plan) = planned(services, &prefix, &wanted).await.map_err(|failures| refused(failures, &prefix, target))?;
        let duty = |name: &Name| machine_address(id.name(), Some(Segment::Daemon(name.clone())));
        let owner_of = |change: &Change| {
            let name = change.service.name.strip_prefix(&prefix)?.parse::<Name>().ok()?;
            match name.as_ref() {
                BACKUP | BACKUP_PRUNE | BACKUP_SANITIZED | COLLECTOR | LIVENESS | MONITOR | OUTBOX_RELAY => (!unread.contains_key(&name)).then(|| duty(&name)),
                _ => Some(Segment::Daemon(name).into()).filter(|owner| includes(owner) && !programs.failures.contains_key(owner)),
            }
        };
        let scoped = plan.stages().flatten().filter(|change| {
            whole
                || match change.action {
                    Action::Remove => false,
                    Action::Overridden(_) => wanted.iter().any(|service| service.id == change.service),
                    Action::Unchanged | Action::Install | Action::Stop | Action::Start | Action::Restart | Action::Reload => true,
                }
        });
        let read = scoped.filter_map(|change| Some((owner_of(change)?, change)));
        let suppliers = || placement.resources.instances.iter().filter(|instance| instance.placed.provider().is_some()).map(Instance::name);
        let pending = programs.daemons.iter().map(|daemon| (Address::from(&daemon.id), unresolved(daemon, values, (services, &operator.project), suppliers()))).collect();
        let mut supervised = Supervised::read(&wanted, &observed, self.state, &pending, read);
        supervised.failures.extend(programs.failures.into_iter().map(|(owner, error)| error.at(owner)));
        let (waiting, failed): (Vec<_>, Vec<_>) = unread.into_iter().partition_map(|(name, error)| match error {
            DeploymentError::Unsupplied(_) => Either::Left((duty(&name), ResourceObservation::unread(&error.to_string()))),
            error => Either::Right(error.at(duty(&name))),
        });
        supervised.live.extend(waiting);
        supervised.failures.extend(failed);
        Ok(supervised)
    }
}

pub(crate) async fn supervised(planner: &Planner<'_>, placement: &Placement, machines: &BTreeMap<Name, Reached>, state: &Snapshot) -> Vec<(Name, Result<Supervised, DeploymentError>)> {
    let hosts = planner.named.machines.iter().filter_map(|machine| {
        let id = &machine.id;
        let reached = machines.get(id.name()).filter(|_| planner.supervises(placement, id.name()))?;
        Some(Host { planner, placement, state, id, reached })
    });
    each(hosts, planner.bound, async |host| (host.id.name().clone(), Box::pin(host.read()).await)).await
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
