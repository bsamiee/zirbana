use core::slice;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use oci_spec::image::Arch;
use serde_json::json;
use zirbana::daemon::HostDuty;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_machine::Machine;
use zirbana_placement::services::{Instance, ServicePlacement};
use zirbana_postgres::docker::Turn;
use zirbana_postgres::replication::Mode;
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::graph::{DataEffect, Interruption};
use zirbana_provisioning::record::Record;
use zirbana_service_manager::liveness::{self, Start};
use zirbana_service_manager::plan::{Action, Change, Comparison, Difference, Plan};
use zirbana_service_manager::{Activation, Observation, ProcessState, Service, ServiceError, ServiceManager};
use zirbana_state::records::Fingerprint;

use super::Findings;
use crate::DeploymentError;
use crate::changes::comparison::{Field, Reading, private_readings};
use crate::changes::observation::ResourceObservation;
use crate::errors::refused;
use crate::host::each;
use crate::host::ownership::NAMESPACE;
use crate::machines::bootstrap::Destination;
use crate::machines::daemons::{ProjectServices, UnitName, manager};
use crate::machines::hosts::Reached;
use crate::machines::supervisor::{self, Settings};
use crate::network::connectivity::Connectivity;
use crate::network::ingress;
use crate::observation::duties::HostDuties;
use crate::plan::Draft;
use crate::plan::notes::Note;
use crate::services::members::{Attendance, Attended};
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::services::postgres::queues::relays::RelayHost;
use crate::state::Snapshot;
use crate::state::record::MemberDuty;
use crate::state::work::Infrastructure;
use crate::state::work::duties::Duty;
use crate::state::work::machines::{Activity, Daemon, Unit, UnitSecrets};
use crate::state::work::observed::{Observed, Program};
use crate::state::work::steps::StepKind;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
struct Baseline<'record> {
    unit: Option<&'record Unit>,
    secrets: Option<&'record UnitSecrets>,
    program: Option<&'record [u8; 32]>,
}

impl<'record> From<Option<&'record Record<Infrastructure>>> for Baseline<'record> {
    fn from(record: Option<&'record Record<Infrastructure>>) -> Self {
        let Some(record) = record else { return Self::default() };
        let daemon = record.current.as_ref().and_then(|request| request.work_of::<Daemon>());
        Self {
            unit: record.outputs_of::<Daemon>().or_else(|| record.outputs_of::<Duty>()),
            secrets: record.secrets_of::<Daemon>().or_else(|| record.secrets_of::<Duty>()),
            program: daemon.and_then(|daemon| daemon.binary_sha256.as_ref()),
        }
    }
}

struct Host<'plan> {
    draft: &'plan Draft<'plan>,
    exchange: &'plan MessageExchange,
    connectivity: &'plan Connectivity<'plan>,
    id: &'plan Id<{ Kind::Machine }>,
    reached: &'plan Reached,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATIONS]

impl ResourceObservation {
    fn supervised(service: &Service, change: &Change, Baseline { unit: registered, secrets, program: baseline }: Baseline<'_>, comparison: &Comparison, pending: &BTreeSet<Difference>) -> Self {
        let Comparison { status, enabled, is_installed, program, declared, installed, differences } = comparison;

        // --- [SETTINGS]

        let unit = joined([Some(&declared.fields), registered.map(|unit| &unit.settings), Some(&installed.fields)]).filter_map(|(name, [declared, recorded, live])| {
            let shown = |entries: Option<&Vec<String>>| entries.map(|entries| json!(entries)).into();
            Field::compared(name, [shown(declared), registered.map_or(Reading::Unknown, |_| shown(recorded)), shown(live)])
        });
        let environment = joined([Some(&declared.variables), secrets.map(|secrets| &secrets.variables), Some(&installed.variables)]).filter_map(|(name, [declared, recorded, live])| {
            let difference = Difference::Variable(name.clone());
            let is_pending = pending.contains(&difference);
            let missing = registered.map_or(Reading::Unknown, |_| Reading::Absent);
            let [declared, recorded, live] = private_readings(declared.filter(|_| !is_pending), recorded, missing, live, Reading::Absent);
            Field::compared(difference.to_string(), [if is_pending { Reading::Unknown } else { declared }, recorded, live])
        });
        let installed = program.installed.map(hex::encode);
        let uploaded = program.source.and_then(|digest| {
            let recorded = Reading::known(baseline.map(hex::encode));
            Field::compared(Difference::Program.to_string(), [json!(hex::encode(digest)).into(), recorded, installed.as_ref().map(|value| json!(value)).into()])
        });

        // --- [STATE]

        let process = status.as_ref().map(|status| match status.process {
            ProcessState::Running { .. } => "running".to_owned(),
            ProcessState::Ended(ended) => ended.to_string(),
            ProcessState::NotLoaded => status.active.map_or_else(|| "not loaded".to_owned(), |state| state.to_string()),
        });
        let process = process.unwrap_or_else(|| "unknown, as no manager reads its unit".to_owned());
        let (expected, former) = (Activity::expected(service), registered.and_then(|unit| unit.process));
        let activity = status.as_ref().map(|status| {
            let stopped = [expected, former].into_iter().flatten().find(|activity| *activity == Activity::Stopped && !status.needs_stop());
            let running = (status.is_active() || status.finished && service.trigger.schedule().is_none()).then_some(Activity::Running);
            stopped.or(running).map_or(Either::Right(&process), Either::Left)
        });
        let mismatch = |difference: Difference, declared: bool| {
            let is_different = differences.contains(&difference);
            Field::of(difference.to_string(), declared, registered.map(|_| declared), declared != is_different)
        };
        let state = [
            enabled.and_then(|live| Field::of(Difference::Enablement.to_string(), service.start == Activation::Automatic, registered.map(|unit| unit.enabled), live)),
            Field::of(Difference::Process.to_string(), expected, former, activity.map(|activity| activity.either(|activity| json!(activity), |process| json!(process)))),
            mismatch(Difference::Loaded, true),
            mismatch(Difference::Interrupted, false),
        ];

        // --- [EVIDENCE]

        let fields = unit.chain(environment).chain(uploaded).chain(state.into_iter().flatten()).collect::<Vec<_>>();
        let drifted = fields.iter().filter(|field| field.is_drifted()).map(|field| field.name.clone());
        let differs = differences.difference(pending).map(ToString::to_string).chain(drifted).collect::<BTreeSet<_>>();
        let exchange = change.exchange();
        let is_interrupted = exchange.is_some_and(|exchange| exchange.transition.is_interruption()) || differences.contains(&Difference::Interrupted);
        let effects = (if is_interrupted { Interruption::Service } else { Interruption::None }, DataEffect::None);
        let shared = exchange.into_iter().flat_map(|exchange| &exchange.files).filter(|(_, file)| file.needs.is_some() && !file.readers.is_empty());
        let readers = shared.map(|(path, file)| (path.display().to_string(), file.readers.iter().map(|reader| reader.name.clone()).collect()));
        let (state, observed) = match change.action {
            _ if !is_installed => (ObservedState::Absent, Some(Program { installed, ..Program::default() })),
            Action::Unchanged if differs.is_empty() && pending.is_empty() => (ObservedState::Current, None),
            _ => (differs.clone().into(), Some(Program { installed, process: Some(process), differs, readers: readers.collect() })),
        };
        Self { state, effects: Some(effects), fields: BTreeMap::from([(None, fields)]), observed: observed.map(Observed::Program), .. }
    }
}

fn joined<T>(sides: [Option<&BTreeMap<String, T>>; 3]) -> impl Iterator<Item = (&String, [Option<&T>; 3])> {
    let names = sides.into_iter().flatten().flat_map(BTreeMap::keys).collect::<BTreeSet<_>>();
    names.into_iter().map(move |name| (name, sides.map(|side| side?.get(name))))
}

impl Findings {
    pub(crate) fn of_services<'plan>(
        wanted: &[Service],
        state: &Snapshot,
        pending: &BTreeMap<Address, BTreeSet<Difference>>,
        changes: impl Iterator<Item = (Address, &'plan Change)>,
    ) -> (Self, BTreeSet<Address>) {
        let wanted = wanted.iter().map(|service| (&service.id, service)).collect::<BTreeMap<_, _>>();
        changes.partition_map(|(address, change)| match (&change.action, wanted.get(&change.service).zip(change.comparison.as_ref())) {
            (Action::Overridden(paths), _) => {
                let error = ServiceError::Overridden { service: change.service.clone(), paths: paths.clone() };
                Either::Left(Self::from((address, DeploymentError::from(error))))
            }
            (_, Some((service, comparison))) => {
                let observation = ResourceObservation::supervised(service, change, state.record(&address).into(), comparison, pending.get(&address).unwrap_or(&BTreeSet::new()));
                Either::Left(Self::from((address, observation)))
            }
            (_, None) => Either::Right(address),
        })
    }
}

// --- [MACHINES]

impl Host<'_> {
    async fn read(&self) -> Result<(Findings, BTreeSet<Address>, Observation), DeploymentError> {
        let Self { draft, connectivity: Connectivity { placement, state, .. }, id, reached, .. } = *self;
        let machine = Machine::from(reached.connection.clone());
        let Destination { home, architecture } = Destination::read(&machine, id.name()).await?;
        let services = ProjectServices::new(draft, manager(machine, &home), Some(id));
        let entrances = ingress::entrances(placement, state);
        let instances = placement.resources.instances.iter().filter_map(|instance| instance.on(id.name())).collect::<Vec<_>>();
        let duties = HostDuties { operator: draft, placement, state, machine: id, entrances: &entrances, instances: &instances, serves: draft.serves(placement, id.name()) };
        let relay = RelayHost { exchange: self.exchange, connectivity: self.connectivity, machine: id }.relay(None).await.map(|(relay, _)| relay);
        let (duties, members) = tokio::join!(duties.read(relay, &services.manager, &architecture), self.members(&services.manager, &architecture));
        let (mut findings, leaving, units) = self.daemons(&services, duties).await?;
        findings.extend(members);
        Ok((findings, leaving, units))
    }

    // --- [MEMBERS]

    async fn members(&self, manager: &ServiceManager, architecture: &Arch) -> Vec<(Address, Result<ResourceObservation, DeploymentError>)> {
        let Self { draft, connectivity: Connectivity { placement, state, .. }, id, .. } = *self;
        let is_fenced = |server: &Address| state.condition(id.name()).is_some_and(|condition| condition.fences.contains_key(server));
        let attended = placement.resources.instances.iter().filter(|instance| draft.includes(placement, &instance.address())).filter_map(|instance| {
            let duty = state.services.member(instance.name(), Some(id.name())).ok()?.member.duty.as_ref()?;
            let address = instance.address().child(Segment::Machine(id.name().clone()));
            (instance.hosting.runs_on(id.name()) && !is_fenced(&address)).then_some((address, instance, duty))
        });
        each(attended, draft.run.parallel, async |(address, instance, duty)| {
            let expected = if state.is_written_on(instance, id) { Mode::Writing } else { Mode::Following };
            (address, self.member(manager, architecture, (instance.name(), duty, expected)).await)
        })
        .await
    }

    async fn member(&self, manager: &ServiceManager, architecture: &Arch, (instance, duty, expected): (&Name, &MemberDuty, Mode)) -> Result<ResourceObservation, DeploymentError> {
        let project = &self.draft.project;
        let read =
            tokio::join!(Attendance::read(&manager.machine, project, instance), Attended::read(&manager.machine, project, instance), self.draft.host.engine.release(self.id.name(), architecture));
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
            .find_map(|change| Some((change, change.comparison.as_ref()?)))
            .ok_or_else(|| refused(&self.id.into(), format!("holds a unit `{}` that could not be compared", service.id.name)))?;
        let ResourceObservation { state, mut fields, observed, .. } = ResourceObservation::supervised(&service, change.0, baseline, change.1, &BTreeSet::new());

        // --- [SERVER]

        let failure = attended.and_then(|attended| match attended.turn {
            Err(reason) => Some(reason),
            Ok(turn) if turn.lacks_data() || matches!(turn, Turn::Kept { mode: Mode::Waiting | Mode::Diverged, .. }) => Some(turn.to_string()),
            Ok(_) => None,
        });
        let failure = failure.and_then(|failure| Field::of("server", expected, expected, failure));
        let settings = Field::of("settings", (), duty.settings, Fingerprint::of(&installed)?);
        let own = settings.into_iter().chain(failure).collect::<Vec<_>>();
        let differing = |unit: BTreeSet<String>| ObservedState::from(unit.into_iter().chain(own.iter().map(|field| field.name.clone())).collect::<BTreeSet<_>>());
        let state = match state {
            ObservedState::Absent | ObservedState::Unread(_) => state,
            ObservedState::Current => differing(BTreeSet::new()),
            ObservedState::Differs(unit) => differing(unit.into_iter().collect()),
        };
        fields.entry(None).or_default().extend(own);
        Ok(ResourceObservation { state, effects: Some((Interruption::None, DataEffect::None)), fields, observed, .. })
    }

    // --- [DAEMONS]

    async fn daemons(
        &self,
        services: &ProjectServices<'_>,
        duties: impl IntoIterator<Item = (HostDuty, Result<Option<Service>, DeploymentError>)>,
    ) -> Result<(Findings, BTreeSet<Address>, Observation), DeploymentError> {
        let Self { draft, connectivity: Connectivity { placement, state, .. }, id, .. } = *self;
        let (duties, unread): (Vec<_>, BTreeMap<_, _>) = duties.into_iter().partition_map(|(name, duty)| duty.map_or_else(|error| Either::Right((name, error)), Either::Left));
        let includes = |address: &Address| draft.includes(placement, address);
        let programs = services.programs(&placement.resources.daemons, includes).await?;
        let desired = programs.services.into_iter().chain(duties.into_iter().flatten()).collect::<Vec<_>>();
        let observed = services.observe(&desired).await?;
        let plan = services.planned(&desired, &observed)?;
        let duty = |name: HostDuty| Address::from(id).child(name.into());
        let owner_of = |change: &Change| {
            let daemon = services.daemon_id(&change.service.name)?;
            match HostDuty::try_from(daemon.name()) {
                Ok(name) if name != HostDuty::Workloads => (!unread.contains_key(&name)).then(|| duty(name)),
                Ok(_) | Err(_) => Some(Address::from(&daemon)).filter(|owner| includes(owner) && !programs.failures.contains_key(owner)),
            }
        };
        let is_ours = |change: &&Change| match change.action {
            Action::Remove(_) => draft.is_whole(),
            Action::Overridden(_) => draft.is_whole() || desired.iter().any(|service| service.id == change.service),
            Action::Unchanged | Action::Update(_) => true,
        };
        let read = plan.stages().flatten().filter(is_ours).filter_map(|change| Some((owner_of(change)?, change)));
        let suppliers = || placement.resources.instances.iter().filter(|instance| instance.hosting.provider().is_some()).map(Instance::name);
        let pending = programs.daemons.iter().map(|daemon| (Address::from(&daemon.id), services.unresolved(daemon, suppliers()))).collect();
        let (mut findings, leaving) = Findings::of_services(&desired, state, &pending, read);
        findings.extend(programs.failures);
        for (name, error) in unread {
            match error {
                DeploymentError::Unsupplied(_) => findings.extend([(duty(name), ResourceObservation::unread(error.to_string()))]),
                error => findings.extend([error.at(duty(name))]),
            }
        }
        let processes = plan.stages().flatten().filter_map(|change| {
            let status = change.comparison.as_ref()?.status.as_ref()?;
            Some((change.service.name.as_str(), (Start::Process(status.process.pid()?), status.since)))
        });
        let processes = processes.collect::<BTreeMap<_, _>>();
        let supervising = Settings::new(&draft.project, placement, id).filter(|_| processes.contains_key(UnitName::from(HostDuty::Supervisor).service_name(&draft.project).as_str()));
        if let Some(settings) = supervising {
            let records = findings.settle(duty(HostDuty::Supervisor), supervisor::recorded(&services.manager.machine, &draft.project).await);
            findings.extend(records.iter().flat_map(|records| {
                let containers = self.reached.engine.iter().flat_map(|engine| &engine.observed.containers).filter_map(|container| {
                    let probes = container.probes(&NAMESPACE).ok().flatten();
                    supervisor::note(&container.name, records.of(liveness::Kind::Container).get(&container.id), Start::At(container.started?), container.started, probes.as_ref())
                });
                let daemons = processes.iter().filter_map(|(&name, &(start, since))| {
                    supervisor::note(name, records.of(liveness::Kind::Service).get(name), start, since, settings.services.get(name).map(|service| &service.probes))
                });
                containers.chain(daemons).map(|restart| Note::RestartedProgram { machine: id.into(), restart }).collect::<Vec<_>>()
            }));
        }
        Ok((findings, leaving, observed))
    }
}

impl Draft<'_> {
    pub(crate) async fn supervision(&self, connectivity: &Connectivity<'_>, exchange: &MessageExchange) -> (Findings, BTreeMap<Name, Observation>, BTreeMap<Address, Name>) {
        let hosts = self.environment.machines.iter().filter_map(|machine| {
            let reached = self.machines.get(machine.id.name()).filter(|_| self.supervises(connectivity.placement, machine.id.name()))?;
            Some(Host { draft: self, exchange, connectivity, id: &machine.id, reached })
        });
        let read = each(hosts, self.run.parallel, async |host| (host.id.name().clone(), Box::pin(host.read()).await)).await;
        let (mut findings, mut units, mut leaving) = (Findings::default(), BTreeMap::new(), BTreeMap::new());
        for (name, supervised) in read {
            let Some((supervised, gone, observed)) = findings.settle(Address::from(StepKind::Daemons(&name)), supervised) else { continue };
            findings.extend([supervised]);
            units.insert(name.clone(), observed);
            leaving.extend(gone.into_iter().map(|address| (address, name.clone())));
        }
        (findings, units, leaving)
    }
}
