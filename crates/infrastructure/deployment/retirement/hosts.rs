use core::{future::ready, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{OptionFuture, join, join_all};
use itertools::{Either, Itertools, chain};
use zirbana::errors::grouped;
use zirbana::machine::{Machine, Reach};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::{daemon::HostDuty, names::Name};
use zirbana_accounts::ObjectReference;
use zirbana_firewall::{Change, Firewall, Policy};
use zirbana_machine::docker::{Daemon, GROUP, Installation, is_partly_removed};
use zirbana_machine::sysctl;
use zirbana_provisioning::execution::Step;
use zirbana_service_manager::ServiceManager;
use zirbana_ssh::Client;
use zirbana_state::StateFailure;
use zirbana_volumes::mounts;

use super::report::{DockerRemoval, Effect, Forgotten, HostSetting, Outcome, Reason, Target};
use super::selection::{Inputs, Survey};
use super::workloads::Runtime;
use super::{Difference, RemovalError, Removing};
use crate::DeploymentError;
use crate::containers::volumes::shared;
use crate::errors::both;
use crate::host::each;
use crate::host::ownership::{forwarding, owner};
use crate::host::paths::{EngineHome, Location};
use crate::machines::daemons::{ProjectServices, services_on};
use crate::machines::filesystems::exports;
use crate::machines::removal::{Inventory, Uninstall};
use crate::state::volumes::VolumeEntry;
use crate::state::work::steps::{StepKind, operation_timeout};
use crate::state::work::{Infrastructure, Work};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Departure {
    Emptied,
    Forgotten,
}

pub(super) struct Opened {
    pub(super) services: BTreeMap<Name, ServiceManager>,
    pub(super) runtimes: BTreeMap<Name, Runtime>,
    pub(super) settled: Vec<(Address, Result<Effect, DeploymentError>)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SELECTION]

impl Inputs<'_> {
    pub(super) fn behind(&self, jump: &Address) -> impl Iterator<Item = &Machine> {
        let machines = &self.recorded.machines;
        let hop = |machine: &&Machine| machines.iter().find(|hop| machine.connection.jump.as_ref() == Some(&hop.id));
        let is_enrolled = |machine: &&Machine| self.state.hosts.contains_key(machine.id.name()) && self.operator.find::<Machine>(&machine.id).is_none();
        machines.iter().filter(is_enrolled).filter(move |machine| iter::successors(hop(machine), hop).any(|hop| Address::from(&hop.id) == *jump))
    }

    pub(super) fn stranding(&self, jump: &Address, is_leaving: impl Fn(&Name) -> bool) -> Option<Reason> {
        self.crossed(jump, |machine| !is_leaving(machine.name()) && !self.retiring.contains_key(&Address::from(machine)))
    }

    pub(super) fn crossed(&self, jump: &Address, stays: impl Fn(&Id<{ Kind::Machine }>) -> bool) -> Option<Reason> {
        let staying = self.behind(jump).map(|machine| &machine.id).filter(|machine| stays(machine)).map(Address::from).collect::<BTreeSet<_>>();
        (!staying.is_empty()).then_some(Reason::Crossed(staying))
    }
}

impl Survey<'_> {
    pub(super) fn departures(&self) -> Result<BTreeMap<Name, Departure>, DeploymentError> {
        let Some(data) = self.selection.data() else { return Ok(BTreeMap::new()) };
        let state = self.state;
        let refuse = |reason: Option<Reason>| reason.map_or(Ok(()), |reason| Err(RemovalError::refused(reason.to_string())));
        let address = |name: &Name| Address::from(StepKind::Machine(name));
        let dependents = self.dependents(&BTreeMap::new());
        let is_needed =
            |dependent: &Address| self.declares(dependent) || self.protection(dependent).is_some_and(|reason| dependent.kind() != Kind::Instance || matches!(reason, Reason::Granted { .. }));
        let is_forgotten = |machine: &&Machine| {
            matches!(machine.reach(), Reach::Direct(..))
                && state.hosts.contains_key(machine.id.name())
                && self.operator.find::<Machine>(&machine.id).is_none()
                && data.contains(&Address::from(&machine.id))
        };
        let forgotten = self.recorded.machines.iter().filter(is_forgotten).map(|machine| machine.id.name()).collect::<BTreeSet<_>>();
        refuse(forgotten.iter().filter_map(|name| self.protection(&address(name))).find(|reason| matches!(reason, Reason::Granted { .. })))?;
        let stored = forgotten.iter().flat_map(|machine| state.volumes.on(machine)).map(VolumeEntry::owner);
        refuse(stored.filter(|owner| matches!(owner.kind(), Kind::Container | Kind::Process)).find_map(|owner| self.protection(&owner)))?;
        let is_free = |machine: &&Machine| !forgotten.contains(machine.id.name()) && !dependents.get(&Address::from(&machine.id)).is_some_and(|dependents| dependents.iter().any(is_needed));
        let emptied = state.former_machines(self.operator.environment).filter(is_free).filter(|machine| !state.is_occupied(&machine.id)).map(|machine| machine.id.name()).collect::<BTreeSet<_>>();
        let is_leaving = |name: &Name| forgotten.contains(name) || emptied.contains(name);
        forgotten.iter().map(|name| address(name)).try_for_each(|address| refuse(self.stranding(&address, is_leaving)).map_err(|refusal| DeploymentError::from(refusal).at(address)))?;
        let emptied = emptied.iter().filter(|name| self.stranding(&address(name), is_leaving).is_none()).map(|name| (*name, Departure::Emptied));
        Ok(emptied.chain(forgotten.iter().map(|name| (*name, Departure::Forgotten))).map(|(name, departure)| (name.clone(), departure)).collect())
    }

    fn dependents(&self, emptied: &BTreeMap<&Name, BTreeSet<&str>>) -> BTreeMap<Address, BTreeSet<Address>> {
        let state = self.state;
        let live = state.records.iter().flat_map(|(address, record)| record.live().map(move |request| (address, request)));
        let assigned = live.filter_map(|(address, request)| match address.segments() {
            [Segment::App(_), Segment::Release] => None,
            _ => machine_of(&request.work).map(|on| (on.into(), [address.clone()])),
        });
        let copied = state.copies().filter_map(|(owner, on, _)| Some((Address::from(on.try_as_machine_ref()?), [Address::from(owner.root().clone())])));
        let stored = state.services.instances.iter().flat_map(|(name, instance)| state.service_volumes(name).map(move |volume| (name, instance, volume)));
        let stored = stored.filter_map(|(name, instance, volume)| {
            let on = volume.machine()?;
            emptied.get(on).is_none_or(|removed| !removed.contains(volume.name())).then(|| (Address::from(StepKind::Machine(on)), [instance.address(name)]))
        });
        grouped(chain!(assigned, copied, stored))
    }

    pub(super) fn allocations(&self, reached: &BTreeMap<Name, Runtime>, emptied: &BTreeMap<&Name, BTreeSet<&str>>) -> Vec<Outcome> {
        let (state, named) = (self.state, self.operator.environment);
        let dependents = self.dependents(emptied);
        let allocated = state.records.iter().filter(|(address, record)| !record.is_vacant() && matches!(address.segments(), [Segment::Machine(_)]));
        let allocated = allocated.map(|(address, _)| address.clone()).collect::<BTreeSet<_>>();
        let enrolled = state.hosts.keys().map(Address::from).collect::<BTreeSet<_>>();
        let known = named.machines.iter().map(|machine| Address::from(&machine.id)).chain(self.retiring.keys().cloned());
        let known = known.chain(self.departing.keys().map(|name| StepKind::Machine(name).into())).collect::<BTreeSet<_>>();
        let is_entered = |address: &Address| state.former_machines(named).any(|machine| Address::from(&machine.id) == *address && state.is_occupied(&machine.id));
        let dropped = allocated.iter().chain(&enrolled).chain(dependents.keys()).filter(|machine| !known.contains(*machine)).collect::<BTreeSet<_>>();
        let dropped = dropped.into_iter().map(|machine| {
            let reason = match (state.removable(machine), dependents.get(machine)) {
                (Some(ObjectReference { identity, owner: Some(_), .. }), _) => Reason::Unretired(identity.id.clone()),
                (None, _) if allocated.contains(machine) => Reason::Ordered,
                (_, Some(moving)) if moving.iter().all(|dependent| dependent.kind() != Kind::Instance && self.declares(dependent)) => Reason::Moving(moving.clone()),
                _ if let Some(stranding) = self.stranding(machine, |name| self.departing.contains_key(name)) => stranding,
                _ if is_entered(machine) => Reason::Stated("the definition dropped it, and routes still lead over it. Run `apply` first, which withdraws them there".to_owned()),
                (_, Some(staying)) => Reason::Holding(staying.clone()),
                (_, None) => Reason::Undeclared,
            };
            Outcome::kept(machine.clone(), reason)
        });
        let declared = reached.keys().filter(|name| !self.empties(name)).map(|name| Outcome::kept(Address::from(StepKind::Machine(name)), Reason::Declared));
        declared.chain(dropped).collect()
    }

    // --- [OBSERVATION]

    pub(super) async fn open_emptied(&self, reached: &BTreeMap<Name, Runtime>, is_unread: bool) -> Opened {
        let recorded = self.as_recorded();
        let open = async |machine: &Machine| {
            (!is_unread).ok_or_else(|| RemovalError::refused("a machine of the definition did not answer, and it can be the same server"))?;
            let client = recorded.open(machine, self.state.into()).await?;
            let host = zirbana_machine::Machine::from(client.clone());
            let runtime = match Runtime::read(recorded.engine(&client)?, ready(Ok(BTreeSet::new()))).await {
                Ok(runtime) => Some(runtime),
                Err(_) if is_docker_absent(&host).await? => None,
                Err(error) => return Err(error),
            };
            Ok::<_, DeploymentError>((services_on(host).await?, runtime))
        };
        let opened = each(self.emptied_machines(), recorded.run.parallel, async |machine| (machine.id.name(), open(machine).await)).await;
        let (read, lost): (Vec<_>, Vec<_>) = opened.into_iter().partition_map(|(name, opened)| match opened {
            Ok((services, runtime)) => Either::Left((name.clone(), services, runtime)),
            Err(error) => Either::Right((StepKind::Machine(name).into(), Err(unread(name, error)))),
        });
        let engines = read.iter().filter_map(|(name, _, runtime)| Some((name.clone(), runtime.as_ref()?.engine.clone()))).collect::<Vec<_>>();
        let is_known = |name: &Name, engine: &str| reached.values().any(|runtime| runtime.engine == engine) || engines.iter().any(|(other, known)| known == engine && other < name);
        let (known, separate): (Vec<_>, Vec<_>) = read.into_iter().partition(|(name, _, runtime)| runtime.as_ref().is_some_and(|runtime| is_known(name, &runtime.engine)));
        let forgotten = |name: &Name| {
            let address = Address::from(StepKind::Machine(name));
            (address.clone(), Ok(Effect::Forgotten(Forgotten::Machine(address))))
        };
        let shared = known.iter().map(|(name, ..)| match self.state.volumes.stored_on(name).map(VolumeEntry::owner).collect::<BTreeSet<_>>() {
            data if data.is_empty() => forgotten(name),
            data => (StepKind::Machine(name).into(), Err(Reason::Data(data).into())),
        });
        let settled = chain!(self.departing.keys().filter(|name| self.forgets(name)).map(forgotten), shared, lost).collect();
        let (services, runtimes): (BTreeMap<_, _>, Vec<_>) = separate.into_iter().map(|(name, services, runtime)| ((name.clone(), services), runtime.map(|runtime| (name, runtime)))).unzip();
        Opened { services, runtimes: runtimes.into_iter().flatten().collect(), settled }
    }

    pub(super) async fn emptying(
        &self,
        opened: &BTreeMap<Name, ServiceManager>,
        machines: &BTreeMap<Name, Runtime>,
        docker: &[DockerRemoval],
        kept: &[Outcome],
        emptied: &BTreeMap<&Name, BTreeSet<&str>>,
    ) -> Vec<(Address, Result<Effect, DeploymentError>)> {
        let state = self.state;
        let review = async |name: &Name, services: &ServiceManager| {
            let is_here = |target: &&Target| matches!(target, Target::Container { machine, .. } | Target::Network { machine, .. } if machine.name() == name);
            let mut staying = kept.iter().map(|outcome| &outcome.target).filter(is_here).peekable();
            staying.peek().is_none().ok_or_else(|| Reason::Stated(format!("{} stays, and with it the units, the engine and Docker", staying.format(", "))))?;
            state.mounted_elsewhere(name, |client| self.departing.contains_key(client)).map_or(Ok(()), |served| Err(Reason::Stated(served)))?;
            let leaving = docker.iter().filter(|removal| removal.machine.name() == name);
            let gone = leaving.clone().map(|removal| removal.id.as_str()).collect();
            let mounted = state.volumes.on(name).filter(|volume| volume.shared_filesystem().is_some()).map(VolumeEntry::name);
            let removed = chain!(leaving.flat_map(|removal| &removal.volumes).map(String::as_str), emptied.get(name).into_iter().flatten().copied(), mounted).collect::<BTreeSet<_>>();
            let stored = state.volumes.stored_on(name).filter(|volume| !removed.contains(volume.name())).map(VolumeEntry::owner);
            let stored = stored.flat_map(|owner| match state.services.server(&owner) {
                Some((service, instance)) => instance.data(service),
                None => BTreeSet::from([owner]),
            });
            let stored = stored.collect::<BTreeSet<_>>();
            let observing = async {
                let inventory = machines.get(name).map(|runtime| runtime.storage.get_or_try_init(|| Inventory::read(&runtime.docker)));
                let engine = Uninstall::observe(services, &self.operator.project, OptionFuture::from(inventory).await.transpose()?, (&gone, &removed)).await?;
                Ok::<_, DeploymentError>((engine, self.settings(name, services).await?))
            };
            let (engine, settings) = observing.await.map_err(|error| unread(name, error))?;
            let is_done = engine.is_done() && settings.is_empty();
            (!is_done || stored.is_empty()).then_some(Effect::Host { engine, settings }).ok_or_else(|| DeploymentError::from(Reason::Data(stored)))
        };
        join_all(opened.iter().map(async |(name, services)| (StepKind::Machine(name).into(), review(name, services).await))).await
    }

    async fn settings(&self, name: &Name, services: &ServiceManager) -> Result<BTreeSet<HostSetting>, DeploymentError> {
        let (state, project) = (self.state, &self.operator.project);
        let forwards = state.record(&StepKind::Forwarding(name).into()).is_some();
        let profiles = [state.managed(name).profile.then(|| owner(project).simple().to_string()), forwards.then(|| forwarding(project))];
        let owners = state.firewall_owners(project, name);
        let rules = async {
            let installed = OptionFuture::from(owners.first().map(|_| Firewall::observe(&services.machine))).await.transpose()?.flatten();
            Ok(installed.filter(|installed| owners.iter().any(|&owner| installed.owners.policy(owner).is_some())).map(|_| HostSetting::Firewall))
        };
        let sysctls = join_all(profiles.into_iter().flatten().map(async |profile| Ok(sysctl::observe(&services.machine, &profile, []).await?.profile)));
        let (rules, sysctls) = join(rules, sysctls).await;
        let (rules, sysctls) = both(rules, sysctls.into_iter().collect::<Result<Vec<_>, DeploymentError>>())?;
        let sysctls = sysctls.into_iter().flatten().next().map(|_| HostSetting::Sysctls);
        let mounts = state.mounts_on(name).next().map(|_| HostSetting::Mounts);
        let served = state.exports_on(name).next().map(|_| HostSetting::Exports);
        Ok(chain!(mounts, served, rules, sysctls).collect())
    }
}

pub(super) fn machine_of(work: &Work) -> Option<&Id<{ Kind::Machine }>> { if let Work::Container(_) | Work::Daemon(_) = work { work.machines().next() } else { None } }

fn unread(name: &Name, error: DeploymentError) -> DeploymentError {
    let address = Address::from(StepKind::Machine(name));
    let reason = format!("the definition dropped it, and it was not read: {}. Run `destroy` once it answers, or forget it with `--delete {address}`", Report::new(error));
    Reason::Unnamed(reason).into()
}

async fn is_docker_absent(host: &zirbana_machine::Machine) -> Result<bool, DeploymentError> {
    Ok(match Installation::observe(host, GROUP).await? {
        Installation { release: None, daemon: Daemon::Stopped, cli, .. } => !cli || is_partly_removed(host, &EngineHome::System.path(Location::DockerReceipt)).await?,
        Installation { .. } => false,
    })
}

// --- [REMOVAL]

impl Removing<'_> {
    pub(super) async fn stop(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let address = &step.change.address;
        let (_, runtime) = self.host(address)?;
        let machine = &runtime.docker.host().machine;
        (!machine.is_local()).ok_or_else(|| RemovalError::refused("the supervisor of its machine has no SSH connection"))?;
        let services = services_on(machine.clone()).await?;
        let state = self.claimed.state();
        let survey = self.survey(&state);
        let is_included = |daemon: &Id<{ Kind::Daemon }>| match StepKind::of(address) {
            Some(StepKind::Duty(_, timer)) => daemon.name() == timer,
            _ => HostDuty::try_from(daemon.name()) != Ok(HostDuty::Backup) && survey.protection(&daemon.into()).is_none(),
        };
        step.admit().await?;
        ProjectServices::new(&self.claimed, services, None).reconcile(&[], &is_included, None).await
    }

    pub(super) async fn empty(&self, step: &Step<'_, Infrastructure, DeploymentError>, effect: &Effect) -> Result<(), DeploymentError> {
        let name = step.change.address.on_machine().0.ok_or_else(|| self.plan.stale(Difference::Observed))?;
        let client = match effect {
            Effect::Host { engine, settings } => Some(self.clean(step, self.claimed.require::<Machine>(name)?, engine, settings).await?),
            _ => None,
        };
        let leaving = self.inputs.leaving();
        self.claimed.leave_meshes(name, client.as_ref(), |member| leaving.contains(member)).await?;
        let is_forgotten = self.inputs.forgets(name);
        let forgetting = self.claimed.claim.update(|draft| {
            if is_forgotten || draft.volumes.stored_on(name).next().is_none() {
                draft.forget_machine(name);
                draft.forget_operated(name);
            }
            Ok::<_, StateFailure>(())
        });
        Ok(forgetting.await?)
    }

    async fn clean(&self, step: &Step<'_, Infrastructure, DeploymentError>, machine: &Machine, engine: &Uninstall, settings: &BTreeSet<HostSetting>) -> Result<Client, DeploymentError> {
        let (claimed, name, within) = (&self.claimed, machine.id.name(), operation_timeout(&step.change.address));
        let (state, project) = (claimed.state(), &claimed.project);
        let runtime = self.machines.contains_key(name).then(|| self.runtime(name)).transpose()?;
        let client = claimed.open(machine, (&*state).into()).await?;
        let host = zirbana_machine::Machine::from(client.clone());
        let services = services_on(host.clone()).await?;
        let changed = || DeploymentError::from(self.plan.stale(Difference::Observed));
        let docker = match runtime {
            Some(runtime) => Some(runtime.current().await?),
            None if is_docker_absent(&host).await? => None,
            None => return Err(changed()),
        };
        step.admit().await?;
        if settings.contains(&HostSetting::Mounts) {
            step.bounded(shared::leave(&state, name, &host, docker, state.volumes.on(name))).await??;
        }
        step.bounded(Box::pin(engine.complete(claimed, &services, docker, within / 2, changed))).await??;
        for setting in settings {
            step.admit().await?;
            match setting {
                HostSetting::Mounts => step.bounded(mounts::release(&host, state.mounts_on(name), within / 2)).await??,
                HostSetting::Exports => step.bounded(exports::withdraw(&host, state.exports_on(name), within)).await??,
                HostSetting::Firewall =>
                    for owner in state.firewall_owners(project, name) {
                        step.bounded(Firewall { machine: &host, owner }.reconcile(Change::Set, &Policy::NONE, within)).await??;
                    },
                HostSetting::Sysctls => {
                    step.bounded(sysctl::reconcile(&host, &owner(project).simple().to_string(), &BTreeMap::new())).await??;
                    step.bounded(claimed.stop_forwarding(&host)).await??;
                }
            }
        }
        Ok(client)
    }
}
