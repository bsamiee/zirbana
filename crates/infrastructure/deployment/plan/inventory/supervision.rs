use core::slice;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, EitherOrBoth, Itertools};
use oci_spec::image::Arch;
use serde_json::{Value, json};
use zirbana::daemon::HostDuty;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_machine::Machine;
use zirbana_placement::placement::Placement;
use zirbana_placement::services::{Instance, ServicePlacement};
use zirbana_postgres::docker::Turn;
use zirbana_postgres::replication::Mode;
use zirbana_provisioning::graph::{DataEffect, Interruption};
use zirbana_provisioning::record::Record;
use zirbana_service_manager::plan::{Action, Change, Comparison, Difference, Plan, Process, Registration};
use zirbana_service_manager::{Activation, Manager, Observation, ProcessState, Service, ServiceError, ServiceManager, ServiceStatus};
use zirbana_state::records::Fingerprint;

use super::{Inventory, each};
use crate::DeploymentError;
use crate::changes::comparison::{Field, Reading, private_readings};
use crate::changes::machine_address;
use crate::changes::observation::{ObservedState, ResourceObservation};
use crate::definition::values::Values;
use crate::errors::refused;
use crate::machines::bootstrap::Destination;
use crate::machines::daemons::{ProjectServices, located, manager, related};
use crate::machines::hosts::Reached;
use crate::machines::supervisor::{Probes, Records, Settings, Start};
use crate::network::connectivity::Connectivity;
use crate::network::ingress;
use crate::observation::duties::HostDuties;
use crate::operator::Operator;
use crate::plan::Planner;
use crate::plan::notes::Note;
use crate::services::members::{Attendance, Attended};
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::services::postgres::queues::relays::RelayHost;
use crate::state::Snapshot;
use crate::state::record::MemberDuty;
use crate::state::work::duties::Duty;
use crate::state::work::machines::{Activity, Binary, Daemon, Unit, UnitSecrets};
use crate::state::work::observed::{Observed, Program};
use crate::state::work::{Infrastructure, Resource, Settled};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct Supervised {
    pub(crate) observations: BTreeMap<Address, ResourceObservation>,
    pub(crate) leaving: BTreeSet<Address>,
    pub(crate) failures: Vec<DeploymentError>,
    notes: Vec<String>,
    units: Option<Observation>,
}

#[derive(Default)]
struct Baseline<'record> {
    unit: Option<&'record Unit>,
    secrets: Option<&'record UnitSecrets>,
    program: Option<&'record [u8; 32]>,
}

impl<'record> From<Option<&'record Record<Infrastructure>>> for Baseline<'record> {
    fn from(record: Option<&'record Record<Infrastructure>>) -> Self {
        let Some(record) = record else { return Self::default() };
        let daemon = record.current.as_ref().and_then(|request| Daemon::work(&request.work));
        Self {
            unit: record.outputs_of::<Daemon>().or_else(|| record.outputs_of::<Duty>()),
            secrets: record.secrets_of::<Daemon>().or_else(|| record.secrets_of::<Duty>()),
            program: daemon.and_then(|daemon| if let Binary::Uploaded { sha256, .. } = &daemon.binary { sha256.as_ref() } else { None }),
        }
    }
}

struct Host<'plan> {
    planner: &'plan Planner<'plan>,
    placement: &'plan Placement,
    state: &'plan Snapshot,
    exchange: &'plan MessageExchange,
    connectivity: &'plan Connectivity<'plan>,
    id: &'plan Id<{ Kind::Machine }>,
    reached: &'plan Reached,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATIONS]

impl ResourceObservation {
    fn supervised(service: &Service, change: &Change, Baseline { unit: registered, secrets, program: baseline }: Baseline<'_>, comparison: &Comparison, pending: &BTreeSet<Difference>) -> Self {
        let Comparison { registration, enabled, is_installed, program, settings, variables, differences } = comparison;

        // --- [SETTINGS]

        let unit = joined(settings, registered.map(|unit| &unit.settings)).filter_map(|(name, [declared, recorded, live])| {
            let shown = |entries: Option<&Vec<String>>| entries.map(|entries| json!(entries)).into();
            Field::compared(name, [shown(declared), registered.map_or(Reading::Unknown, |_| shown(recorded)), shown(live)])
        });
        let environment = joined(variables, secrets.map(|secrets| &secrets.variables)).filter_map(|(name, [declared, recorded, live])| {
            let difference = Difference::Variable(name.clone());
            let is_pending = pending.contains(&difference);
            let missing = registered.map_or(Reading::Unknown, |_| Reading::Absent);
            let [declared, recorded, live] = private_readings(declared.filter(|_| !is_pending), recorded, missing, live, Reading::Absent);
            Field::compared(difference.to_string(), [if is_pending { Reading::Unknown } else { declared }, recorded, live])
        });
        let installed = program.installed.map(hex::encode);
        let uploaded = program.source.and_then(|digest| {
            Field::compared(Difference::Program.to_string(), [json!(hex::encode(digest)).into(), Reading::known(baseline.map(hex::encode)), installed.as_ref().map(|value| json!(value)).into()])
        });

        // --- [STATE]

        let process = match registration {
            Registration::Unknown => "unknown, as no manager reads its unit".to_owned(),
            Registration::Absent => "not loaded".to_owned(),
            Registration::Loaded(status) => match status.process {
                ProcessState::Running { .. } => "running".to_owned(),
                ProcessState::Ended(ended) => ended.to_string(),
                ProcessState::NotLoaded => status.active.map_or_else(|| "not loaded".to_owned(), |state| state.to_string()),
            },
        };
        let (expected, former) = (Activity::expected(service), registered.and_then(|unit| unit.process));
        let is_stopped = [expected, former].contains(&Some(Activity::Stopped)) && !registration.status().is_some_and(ServiceStatus::needs_stop);
        let activity = match registration {
            Registration::Unknown => Reading::Unknown,
            Registration::Absent | Registration::Loaded(_) if is_stopped => json!(Activity::Stopped).into(),
            Registration::Loaded(status) if status.is_active() || status.finished && service.trigger.schedule().is_none() => json!(Activity::Running).into(),
            Registration::Absent | Registration::Loaded(_) => json!(process).into(),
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

        let fields = unit.chain(environment).chain(uploaded).chain(state.into_iter().flatten()).collect::<Vec<_>>();
        let drifted = fields.iter().filter(|field| field.is_drifted()).map(|field| field.name.clone());
        let differs = differences.difference(pending).map(ToString::to_string).chain(drifted).collect::<BTreeSet<_>>();
        let is_ending = matches!(&change.action, Action::Update(update) if matches!(update.process, Process::Restart { .. } | Process::Stop));
        let is_interrupted = is_ending || differences.contains(&Difference::Interrupted);
        let effects = (if is_interrupted { Interruption::Service } else { Interruption::None }, DataEffect::None);
        let shared = change.files().into_iter().flatten().filter(|(_, file)| file.needs().is_some() && !file.readers.is_empty());
        let readers = shared.map(|(path, file)| (path.display().to_string(), file.readers.iter().map(|reader| reader.name.clone()).collect()));
        let (state, observed) = match change.action {
            _ if !is_installed => (ObservedState::Absent, Some(Program { installed, ..Program::default() })),
            Action::Unchanged(_) if differs.is_empty() && pending.is_empty() => (ObservedState::Current, None),
            _ => (differs.clone().into(), Some(Program { installed, process: Some(process), differs, readers: readers.collect() })),
        };
        Self { state, effects: Some(effects), fields: BTreeMap::from([(None, fields)]), observed: observed.map(Observed::Program) }
    }
}

fn joined<'compared, T>(
    compared: &'compared BTreeMap<String, EitherOrBoth<T>>,
    recorded: Option<&'compared BTreeMap<String, T>>,
) -> impl Iterator<Item = (&'compared String, [Option<&'compared T>; 3])> {
    let names = compared.keys().chain(recorded.into_iter().flat_map(BTreeMap::keys)).collect::<BTreeSet<_>>();
    names.into_iter().map(move |name| {
        let pair = compared.get(name).map(EitherOrBoth::as_ref);
        let (declared, live) = (pair.and_then(EitherOrBoth::left), pair.and_then(EitherOrBoth::right));
        (name, [declared, recorded.and_then(|held| held.get(name)), live])
    })
}

impl Supervised {
    pub(crate) fn read<'plan>(wanted: &[Service], state: &Snapshot, pending: &BTreeMap<Address, BTreeSet<Difference>>, changes: impl Iterator<Item = (Address, &'plan Change)>) -> Self {
        let wanted = wanted.iter().map(|service| (&service.id, service)).collect::<BTreeMap<_, _>>();
        let (observations, absent): (_, Vec<_>) = changes.partition_map(|(address, change)| match (&change.action, wanted.get(&change.service).zip(change.comparison())) {
            (Action::Overridden(paths), _) => {
                let error = ServiceError::Overridden { service: change.service.clone(), paths: paths.clone() };
                Either::Right(Err(DeploymentError::from(error).at(address)))
            }
            (_, Some((service, comparison))) => {
                let observation = ResourceObservation::supervised(service, change, state.record(&address).into(), comparison, pending.get(&address).unwrap_or(&BTreeSet::new()));
                Either::Left((address, observation))
            }
            (_, None) => Either::Right(Ok(address)),
        });
        let (leaving, failures) = absent.into_iter().partition_result();
        Self { observations, leaving, failures, ..Self::default() }
    }
}

// --- [MACHINES]

impl Host<'_> {
    async fn read(&self) -> Result<Supervised, DeploymentError> {
        let Self { planner, placement, state, id, reached, .. } = self;
        let machine = Machine::from(reached.connection.clone());
        let Destination { home, architecture } = Destination::read(&machine, id.name()).await?;
        let services = ProjectServices::new(manager(machine, &home), &planner.operator.project, Some(planner.named.id.name()), Some(id), planner.bound);
        let entrances = ingress::entrances(placement, state);
        let instances = placement.resources.instances.iter().filter_map(|instance| instance.on(id.name())).collect::<Vec<_>>();
        let duties = HostDuties {
            operator: &planner.operator,
            environment: planner.named,
            placement,
            state,
            machine: id,
            entrances: &entrances,
            instances: &instances,
            serves: planner.serves(placement, id.name()),
        };
        let relay = RelayHost { exchange: self.exchange, connectivity: self.connectivity, machine: id }.planned();
        let (duties, members) = tokio::join!(duties.read(relay, &services.manager, &architecture), self.members(&services.manager, &architecture));
        let mut supervised = self.daemons(&services, duties).await?;
        for (address, member) in members {
            match member {
                Ok(observation) => drop(supervised.observations.insert(address, observation)),
                Err(error) => supervised.failures.push(error.at(address)),
            }
        }
        Ok(supervised)
    }

    // --- [MEMBERS]

    async fn members(&self, manager: &ServiceManager, architecture: &Arch) -> Vec<(Address, Result<ResourceObservation, DeploymentError>)> {
        let Self { planner, placement, state, id, .. } = self;
        let is_fenced = |server: &Address| state.condition(id.name()).is_some_and(|condition| condition.fences.contains_key(server));
        let attended = placement.resources.instances.iter().filter(|instance| planner.includes(placement, &instance.address())).filter_map(|instance| {
            let duty = state.services.member(instance.name(), Some(id.name())).ok()?.member.duty.as_ref()?;
            let address = instance.address().child(Segment::Machine(id.name().clone()));
            (instance.hosting.runs_on(id.name()) && !is_fenced(&address)).then_some((address, instance, duty))
        });
        each(attended, planner.bound, async |(address, instance, duty)| {
            let expected = if state.is_written_on(instance, id) { Mode::Writing } else { Mode::Following };
            (address, self.member(manager, architecture, (instance.name(), duty, expected)).await)
        })
        .await
    }

    async fn member(&self, manager: &ServiceManager, architecture: &Arch, (instance, duty, expected): (&Name, &MemberDuty, Mode)) -> Result<ResourceObservation, DeploymentError> {
        let Operator { host, project, .. } = &self.planner.operator;
        let read = tokio::join!(Attendance::read(&manager.machine, project, instance), Attended::read(&manager.machine, project, instance), host.engine.release(self.id.name(), architecture));
        let (Some(installed), attended, release) = (read.0?, read.1?, read.2?) else { return Ok(ObservedState::Absent.into()) };

        // --- [UNIT]

        let (service, former) = (installed.service(&release.version)?, manager.settings(&installed.service(&duty.engine)?)?);
        let observed = manager.observe(&service.id.name, slice::from_ref(&service)).await?;
        let plan = Plan::new(manager, &service.id.name, slice::from_ref(&service), &observed)?;
        let unit = Unit { settings: former.fields, enabled: service.start == Activation::Automatic, process: Activity::expected(&service) };
        let secrets = UnitSecrets { variables: former.variables, registration: None };
        let baseline = Baseline { unit: Some(&unit), secrets: Some(&secrets), program: None };
        let change = plan
            .stages()
            .flatten()
            .find_map(|change| Some((change, change.comparison()?)))
            .ok_or_else(|| refused(&self.id.into(), format!("holds a unit `{}` that could not be compared", service.id.name)))?;
        let ResourceObservation { state, mut fields, observed, .. } = ResourceObservation::supervised(&service, change.0, baseline, change.1, &BTreeSet::new());

        // --- [SERVER]

        let failure = attended.and_then(|attended| match attended.turn {
            Err(reason) => Some(reason),
            Ok(turn) if turn.lacks_data() || matches!(turn, Turn::Kept { mode: Mode::Waiting | Mode::Diverged, .. }) => Some(turn.to_string()),
            Ok(_) => None,
        });
        let failure = failure.and_then(|failure| Field::compared("server", [json!(expected).into(), json!(expected).into(), json!(failure).into()]));
        let settings = Field::compared("settings", [Reading::Unknown, json!(duty.settings).into(), json!(Fingerprint::of(&installed)?).into()]);
        let own = settings.into_iter().chain(failure).collect::<Vec<_>>();
        let state = match state {
            ObservedState::Absent | ObservedState::Unread(_) => state,
            ObservedState::Current => own.iter().map(|field| field.name.clone()).collect::<BTreeSet<_>>().into(),
            ObservedState::Differs(differs) => differs.into_iter().chain(own.iter().map(|field| field.name.clone())).collect::<BTreeSet<_>>().into(),
        };
        fields.entry(None).or_default().extend(own);
        Ok(ResourceObservation { state, effects: Some((Interruption::None, DataEffect::None)), fields, observed })
    }

    // --- [DAEMONS]

    async fn daemons(&self, services: &ProjectServices<'_>, duties: impl IntoIterator<Item = (HostDuty, Result<Option<Service>, DeploymentError>)>) -> Result<Supervised, DeploymentError> {
        let Self { planner: Planner { operator, named, bound, .. }, placement, id, .. } = self;
        let (duties, unread): (Vec<_>, BTreeMap<_, _>) = duties.into_iter().partition_map(|(name, duty)| duty.map_or_else(|error| Either::Right((name, error)), Either::Left));
        let whole = self.planner.is_whole();
        let includes = |address: &Address| self.planner.includes(placement, address);
        let here = related(&placement.resources.daemons, id, includes);
        let mut programs = located(&services.manager.machine, Manager::Systemd.default_path().as_ref(), here, *bound).await?;
        let values = Values { document: operator.document, environment: Some(named), secrets: &operator.held.names };
        let (wanted, unfilled) = services.configured(&programs.daemons, &operator.host.root, values, |owner| includes(owner) && !programs.failures.contains_key(owner));
        programs.failures.extend(unfilled);
        let wanted = wanted.into_iter().chain(duties.into_iter().flatten()).collect::<Vec<_>>();
        let observed = services.observe(&wanted).await?;
        let plan = services.planned(&wanted, &observed)?;
        let duty = |name: HostDuty| machine_address(id.name(), Some(name.into()));
        let owner_of = |change: &Change| {
            let daemon = services.daemon_id(&change.service.name)?;
            match HostDuty::try_from(daemon.name()) {
                Ok(name) if name != HostDuty::Workloads => (!unread.contains_key(&name)).then(|| duty(name)),
                Ok(_) | Err(_) => Some(Address::from(&daemon)).filter(|owner| includes(owner) && !programs.failures.contains_key(owner)),
            }
        };
        let scoped = plan.stages().flatten().filter(|change| {
            whole
                || match change.action {
                    Action::Remove(_) => false,
                    Action::Overridden(_) => wanted.iter().any(|service| service.id == change.service),
                    Action::Unchanged(_) | Action::Update(_) => true,
                }
        });
        let read = scoped.filter_map(|change| Some((owner_of(change)?, change)));
        let suppliers = || placement.resources.instances.iter().filter(|instance| instance.hosting.provider().is_some()).map(Instance::name);
        let pending = programs.daemons.iter().map(|daemon| (Address::from(&daemon.id), services.unresolved(daemon, values, suppliers()))).collect();
        let mut supervised = Supervised::read(&wanted, self.state, &pending, read);
        supervised.failures.extend(programs.failures.into_iter().map(|(owner, error)| error.at(owner)));
        let (waiting, failed): (Vec<_>, Vec<_>) = unread.into_iter().partition_map(|(name, error)| match error {
            DeploymentError::Unsupplied(_) => Either::Left((duty(name), ResourceObservation::unread(error.to_string()))),
            error => Either::Right(error.at(duty(name))),
        });
        supervised.observations.extend(waiting);
        supervised.failures.extend(failed);
        let processes = plan.stages().flatten().filter_map(|change| match &change.comparison()?.registration {
            Registration::Loaded(status) if let ProcessState::Running { pid } = status.process => Some((change.service.name.as_str(), (Start::Process(pid), status.since))),
            Registration::Loaded(_) | Registration::Unknown | Registration::Absent => None,
        });
        let processes = processes.collect::<BTreeMap<_, _>>();
        let supervising = Settings::new(&operator.project, placement, id).filter(|_| processes.contains_key(format!("{}{}", services.prefix, HostDuty::Supervisor).as_str()));
        if let Some(settings) = supervising {
            match Records::read(&services.manager.machine, &operator.project).await {
                Ok(records) => {
                    let containers = self.reached.engine.iter().flat_map(|engine| &engine.observed.containers).filter_map(|container| {
                        let probes = Probes::recorded(container.labels()).ok().flatten();
                        records.note((&container.id, &container.name), (Start::At(container.started?), container.started), probes.as_ref())
                    });
                    let daemons = processes.iter().filter_map(|(&name, &start)| records.note((name, name), start, settings.services.get(name).map(|service| &service.probes)));
                    supervised.notes.extend(containers.chain(daemons));
                }
                Err(error) => supervised.failures.push(error.at(duty(HostDuty::Supervisor))),
            }
        }
        Ok(Supervised { units: Some(observed), ..supervised })
    }
}

pub(crate) async fn supervised(
    planner: &Planner<'_>,
    (connectivity, exchange): (&Connectivity<'_>, &MessageExchange),
    machines: &BTreeMap<Name, Reached>,
) -> Vec<(Name, Result<Supervised, DeploymentError>)> {
    let Connectivity { placement, state, .. } = *connectivity;
    let hosts = planner.named.machines.iter().filter_map(|machine| {
        let id = &machine.id;
        let reached = machines.get(id.name()).filter(|_| planner.supervises(placement, id.name()))?;
        Some(Host { planner, placement, state, exchange, connectivity, id, reached })
    });
    each(hosts, planner.bound, async |host| (host.id.name().clone(), Box::pin(host.read()).await)).await
}

impl Inventory {
    pub(crate) fn supervise(&mut self, read: Vec<(Name, Result<Supervised, DeploymentError>)>) {
        for (name, supervised) in read {
            let Some(Supervised { observations, leaving, failures, notes, units }) = self.settle(machine_address(&name, Some(Segment::Daemons)), supervised) else { continue };
            self.observations.extend(observations);
            self.failures.extend(failures);
            self.notes.extend(notes.into_iter().map(|restart| Note::RestartedProgram { machine: Segment::Machine(name.clone()).into(), restart }));
            self.units.extend(units.map(|units| (name.clone(), units)));
            self.leaving.extend(leaving.into_iter().map(|address| (address, name.clone())));
        }
    }
}
