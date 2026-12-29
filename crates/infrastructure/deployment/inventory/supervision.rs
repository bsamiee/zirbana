use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::{Either, EitherOrBoth, Itertools};
use oci_spec::image::Arch;
use serde_json::{Value, json};
use tokio::sync::OnceCell;
use zirbana::daemon::{BACKUP, BACKUP_PRUNE, COLLECTOR, Daemon, LIVENESS, MONITOR, OUTBOX_RELAY};
use zirbana::errors::Subject;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::{literal, names::Name};
use zirbana_machine::{Machine, commands::Privilege};
use zirbana_placement::PlanError;
use zirbana_placement::placement::Placement;
use zirbana_placement::services::{Hosting, Instance};
use zirbana_provisioning::graph::{DataEffect, Interruption};
use zirbana_provisioning::record::Record;
use zirbana_service_manager::plan::{Action, Change, Comparison, Difference};
use zirbana_service_manager::supervision::Start;
use zirbana_service_manager::{Manager, Observation, ProcessState, Service, ServiceError, ServiceManager, ServiceStatus};

use super::{Inventory, Reached, each};
use crate::changes::{ObservedState, ResourceObservation, machine_address};
use crate::continuity::schedule;
use crate::drift::{Field, Reading, private_readings};
use crate::ingress::liveness;
use crate::machines::bootstrap::{Destination, Release, destination};
use crate::machines::daemons::{UNIT, configured, located, manager, planned, refused, related, service, service_prefix, variables};
use crate::monitoring;
use crate::observation::collection;
use crate::values::{Values, deferred};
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

// --- [OBSERVATIONS]

impl ResourceObservation {
    fn supervised(services: &ServiceManager, wanted: &Service, observed: &Observation, change: &Change, held: Option<&Record<Address>>, pending: &BTreeSet<&str>) -> Result<Self, DeploymentError> {
        let outputs = held.and_then(Record::outputs);
        let previous = variables(outputs)?;
        let Comparison { status, enabled, program, is_installed, differences, settings, variables } = services.compare(wanted, observed)?;
        let interruption = match change {
            Change { action: Action::Restart(_), .. } | Change { stop: true, .. } => Interruption::Service,
            _ if differences.contains(&Difference::Interrupted) => Interruption::Service,
            _ => Interruption::None,
        };
        let effects = (interruption, DataEffect::None);
        let process = match &status {
            _ if observed.offline.contains(&wanted.id.scope) => "unknown, as no manager reads its unit".to_owned(),
            Some(ServiceStatus { process: ProcessState::Running { .. }, .. }) => "running".to_owned(),
            Some(ServiceStatus { process: ProcessState::Ended(status), .. }) => status.to_string(),
            Some(ServiceStatus { active: Some(state), .. }) => state.to_string(),
            Some(_) | None => "not loaded".to_owned(),
        };
        let program = program.map(hex::encode);
        let unit = outputs.and_then(|outputs| outputs.values.get(UNIT)?.as_object());
        let recorded = |name: &str| unit.map_or(Reading::Unknown, |unit| unit.get(name).cloned().into());
        let mismatch = |difference: Difference, declared: Value, live: Value| {
            let name = differences.get(&difference)?.to_string();
            let baseline = recorded(&name);
            Field::compared(name, [declared.into(), baseline, live.into()])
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
        let missing = previous.as_ref().map_or(Reading::Unknown, |_| Reading::Absent);
        let entries = variables.into_iter().merge_join_by(previous.into_iter().flatten(), |(name, _), (prior, _)| name.cmp(prior));
        let environment = entries.filter_map(|entry| {
            let (name, [declared, live], remembered) = match entry {
                EitherOrBoth::Both((name, pair), (_, prior)) => (name, pair, Some(prior)),
                EitherOrBoth::Left((name, pair)) => (name, pair, None),
                EitherOrBoth::Right((name, prior)) => (name, [None, None], Some(prior)),
            };
            let unresolved = pending.get(name.as_str());
            let [declared, baseline, actual] = private_readings(declared.as_ref().filter(|_| unresolved.is_none()), remembered.as_ref(), missing.clone(), live.as_ref(), Reading::Absent);
            let stated = unresolved.map_or(declared, |_| Reading::Unknown);
            Field::compared(Difference::Variable(name).to_string(), [stated, baseline, actual])
        });
        let uploaded = wanted.upload.as_ref().and_then(|source| observed.digests.get(source)).and_then(|digest| {
            let baseline = held.and_then(|held| held.standing.as_ref()?.work.get("digest")).filter(|value| !value.is_null());
            Field::compared(Difference::Program.to_string(), [
                json!(hex::encode(digest)).into(),
                baseline.map_or(Reading::Unknown, |value| value.clone().into()),
                program.as_ref().map(|value| json!(value)).into(),
            ])
        });
        let enablement = enabled.and_then(|active| {
            let name = Difference::Enablement.to_string();
            let baseline = recorded(&name);
            Field::compared(name, [Value::Bool(wanted.start != Start::Manual).into(), baseline, Value::Bool(active).into()])
        });
        let process_field = Difference::Process.to_string();
        let prior = unit.and_then(|unit| unit.get(&process_field)?.as_str());
        let required = match wanted.start {
            _ if wanted.stopped => Some("stopped"),
            Start::Manual => None,
            Start::Boot | Start::Login => Some("running"),
        };
        let [declared, applied] = [required, prior].map(|state| state.map_or(Reading::Unknown, |state| Value::from(state).into()));
        let live = match status.as_ref() {
            _ if observed.offline.contains(&wanted.id.scope) => Reading::Unknown,
            _ if [prior, required].contains(&Some("stopped")) && !status.as_ref().is_some_and(ServiceStatus::needs_stop) => Value::from("stopped").into(),
            Some(status) if status.is_active() || status.finished && wanted.schedule.is_none() => Value::from("running").into(),
            _ => json!(&process).into(),
        };
        let details = [
            uploaded,
            enablement,
            Field::compared(process_field, [declared, applied, live]),
            mismatch(Difference::Loaded, json!(true), json!(false)),
            mismatch(Difference::Interrupted, json!(false), json!(true)),
        ];
        let evidence = settings.chain(removed).chain(environment).chain(details.into_iter().flatten()).collect::<Vec<_>>();
        let known = differences.iter().filter(|difference| !matches!(difference, Difference::Variable(name) if pending.contains(name.as_str())));
        let drifted = evidence.iter().filter(|field| field.is_drifted()).map(|field| field.name.clone());
        let differs = known.map(ToString::to_string).chain(drifted).collect::<BTreeSet<_>>();
        Ok(match change.action {
            _ if !is_installed => Self { status: ObservedState::Absent, effects, shown: json!({ "installed": program }), evidence },
            Action::Unchanged if differs.is_empty() && pending.is_empty() => Self { status: ObservedState::Same, effects, shown: Value::Null, evidence },
            _ => {
                let shown = json!({ "process": process, "differs": differs, "installed": program });
                Self { status: ObservedState::Differs(differs), effects, shown, evidence }
            }
        })
    }
}

impl Supervised {
    pub(crate) fn read<'plan, K, S>(
        services: &ServiceManager,
        wanted: &[Service],
        observed: &Observation,
        state: &Snapshot,
        daemons: &[Daemon<K, S>],
        changes: impl Iterator<Item = (Address, &'plan Change)>,
    ) -> Self {
        let wanted = wanted.iter().map(|service| (&service.id, service)).collect::<BTreeMap<_, _>>();
        let declarations = daemons
            .iter()
            .filter_map(|daemon| {
                let pending = daemon.env.iter().filter(|(_, value)| deferred([*value])).map(|(name, _)| name.as_ref()).collect::<BTreeSet<_>>();
                (!pending.is_empty()).then_some((daemon.id.name(), pending))
            })
            .collect::<BTreeMap<_, _>>();
        let (live, absent): (_, Vec<_>) = changes.partition_map(|(address, change)| match (&change.action, wanted.get(&change.service)) {
            (Action::Overridden(paths), _) => {
                let error = ServiceError::Overridden { service: change.service.clone(), paths: paths.clone() };
                Either::Right(Err(DeploymentError::from(error).at(address)))
            }
            (_, Some(service)) => {
                let pending = address.root().try_as_daemon_ref().and_then(|name| declarations.get(name));
                match ResourceObservation::supervised(services, service, observed, change, state.record(&address), pending.unwrap_or(&BTreeSet::new())) {
                    Ok(reading) => Either::Left((address, reading)),
                    Err(error) => Either::Right(Err(error.at(address))),
                }
            }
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
        let Destination { home, architecture } = destination(&machine, id.name()).await?;
        let services = manager(machine, &home);
        let project = &self.planner.operator.project;
        let hosted = self.planner.serves(placement, id.name()).then(async || {
            let here = placement.resources.instances.iter().filter_map(|instance| match &instance.placed.hosting {
                Hosting::Machine { engine, on } if on == *id => Some(Instance { placed: *engine, ..instance.clone() }),
                _ => None,
            });
            let instances = here.collect::<Vec<_>>();
            let asking = reached.engine.as_ref().map(|(docker, ..)| worker::awaited((docker, project), instances.iter().map(Instance::name), &self.state.services, self.planner.bound));
            let (awaited, relay) = match OptionFuture::from(asking).await {
                Some(Ok(awaited)) => {
                    let relay = self.relay(&services, &architecture, &instances, &awaited).await;
                    (awaited, relay)
                }
                Some(Err(error)) => (BTreeSet::new(), Err(error)),
                None => (BTreeSet::new(), Ok(None)),
            };
            let archive = schedule::service(&self.planner.operator, self.planner.named, &instances, schedule::volumes(placement, id), self.state);
            let prune = schedule::deletion_service(&self.planner.operator, self.planner.named, placement, id, self.state);
            (awaited, [(literal!(Name, OUTBOX_RELAY), relay), (literal!(Name, BACKUP), archive), (literal!(Name, BACKUP_PRUNE), prune)])
        });
        let (awaited, hosted) = OptionFuture::from(hosted).await.unzip();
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
        let duties = [(literal!(Name, LIVENESS), liveness), (literal!(Name, COLLECTOR), collector), (literal!(Name, MONITOR), monitor)];
        Ok(Supervised { awaited: awaited.unwrap_or_default(), ..self.daemons(&services, hosted.into_iter().flatten().chain(duties)).await? })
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
                BACKUP | BACKUP_PRUNE | COLLECTOR | LIVENESS | MONITOR | OUTBOX_RELAY => (!unread.contains_key(&name)).then(|| duty(&name)),
                _ => Some(Segment::Daemon(name).into()).filter(|owner| includes(owner) && !programs.failures.contains_key(owner)),
            }
        };
        let scoped = plan.stages().flatten().filter(|change| {
            whole
                || match change.action {
                    Action::Remove(_) => false,
                    Action::Overridden(_) => wanted.iter().any(|service| service.id == change.service),
                    Action::Start(_) | Action::Restart(_) | Action::Install(_) | Action::Unchanged => true,
                }
        });
        let read = scoped.filter_map(|change| Some((owner_of(change)?, change)));
        let mut supervised = Supervised::read(services, &wanted, &observed, self.state, &programs.daemons, read);
        supervised.failures.extend(programs.failures.into_iter().map(|(owner, error)| error.at(owner)));
        let is_pending = |name: &Name| {
            !self.state.services.instances.contains_key(name) && placement.resources.instances.iter().any(|instance| instance.name() == name && instance.placed.machine() == Some(self.id))
        };
        let (pending, failed): (Vec<_>, Vec<_>) = unread.into_iter().partition_map(|(name, error)| match error {
            DeploymentError::Foreign(source)
                if let Some(PlanError::Unconnected { subject, .. }) = source.downcast_ref()
                    && let Subject::Declared(address) = subject.as_ref()
                    && let [Segment::Instance(server)] = address.segments()
                    && is_pending(server) =>
                Either::Left((duty(&name), ResourceObservation::unread("it depends on a server of this change"))),
            error => Either::Right(error.at(duty(&name))),
        });
        supervised.live.extend(pending);
        supervised.failures.extend(failed);
        Ok(supervised)
    }
}

pub(crate) async fn supervised(planner: &Planner<'_>, placement: &Placement, machines: &BTreeMap<Name, Reached>, state: &Snapshot) -> Vec<(Name, Result<Supervised, DeploymentError>)> {
    let checksums = &OnceCell::new();
    let hosts = planner.named.machines.iter().filter_map(|machine| {
        let id = &machine.id;
        let reached = machines.get(id.name()).filter(|_| planner.supervises(placement, id.name()))?;
        Some(Host { planner, placement, state, checksums, id, reached })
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
