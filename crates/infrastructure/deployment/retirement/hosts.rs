use core::{future::ready, iter};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use itertools::{Either, Itertools, chain};
use zirbana::errors::grouped;
use zirbana::machine::{Machine, Reach};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::{daemon::HostDuty, names::Name};
use zirbana_accounts::{ObjectReference, ProviderError, Refusal};
use zirbana_docker::installation::{DaemonState, Installation, is_partly_removed};
use zirbana_firewall::{Firewall, Policy};
use zirbana_machine::sysctl;
use zirbana_provisioning::execution::Step;
use zirbana_service_manager::ServiceManager;
use zirbana_ssh::Client;
use zirbana_volumes::mounts;

use super::report::{Effect, Forgotten, HostSetting, Outcome, Reason, Target};
use super::selection::{Inputs, Survey};
use super::services::data_on;
use super::volumes::Hosts;
use super::workloads::Runtime;
use super::{Removing, refusal};
use crate::DeploymentError;
use crate::containers::volumes::shared;
use crate::host::each;
use crate::host::ownership::{forwarding, owner};
use crate::host::paths::{EngineHome, Location};
use crate::machines::daemons::{ProjectServices, services_on};
use crate::machines::filesystems::exports;
use crate::machines::removal::{Inventory, Uninstall};
use crate::network::ingress::live_endpoints;
use crate::state::Snapshot;
use crate::state::volumes::VolumeEntry;
use crate::state::work::steps::{StepKind, operation_timeout};
use crate::state::work::{Infrastructure, Work};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Departure {
    Emptied,
    Forgotten,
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
        let blocked = || Reason::Blocked(format!("{} can only be reached through it. Remove or forget what is behind it first, or in the same command", staying.iter().format(", ")));
        (!staying.is_empty()).then(blocked)
    }
}

impl Survey<'_> {
    pub(super) fn departures(&self) -> Result<BTreeMap<Name, Departure>, DeploymentError> {
        let Some(data) = self.selection.data() else { return Ok(BTreeMap::new()) };
        let (state, dependents) = (self.state, self.dependents(&BTreeMap::new()));
        let is_forgotten = |machine: &&Machine| {
            matches!(machine.reach(), Reach::Direct(..))
                && state.hosts.contains_key(machine.id.name())
                && self.operator.find::<Machine>(&machine.id).is_none()
                && data.contains(&Address::from(&machine.id))
        };
        let forgotten = self.recorded.machines.iter().filter(is_forgotten).map(|machine| &machine.id).collect::<Vec<_>>();
        let granted = forgotten.iter().filter_map(|machine| self.protection(&Address::from(*machine))).find(|reason| matches!(reason, Reason::Granted { .. }));
        let stored = forgotten.iter().flat_map(|machine| state.volumes.on(machine.name())).map(VolumeEntry::owner);
        let protected = stored.filter(|owner| matches!(owner.kind(), Kind::Container | Kind::Process)).find_map(|owner| self.protection(&owner));
        granted.or(protected).map_or(Ok(()), Err)?;

        let is_needed =
            |dependent: &Address| self.declares(dependent) || self.protection(dependent).is_some_and(|reason| dependent.kind() != Kind::Instance || matches!(reason, Reason::Granted { .. }));
        let is_free = |machine: &&Id<{ Kind::Machine }>| !state.is_occupied(machine) && !dependents.get(&Address::from(*machine)).into_iter().flatten().any(is_needed);
        let emptied = state.former_machines(self.operator.environment).map(|machine| &machine.id).filter(is_free).map(|machine| (machine, Departure::Emptied));
        let leaving = emptied.chain(forgotten.into_iter().map(|machine| (machine, Departure::Forgotten))).map(|(machine, departure)| (machine.name().clone(), departure)).collect::<BTreeMap<_, _>>();
        let stranded = leaving.keys().filter_map(|name| Some((name.clone(), self.stranding(&StepKind::Machine(name).into(), |on| leaving.contains_key(on))?))).collect::<BTreeMap<_, _>>();
        let refused = stranded.iter().find(|(name, _)| leaving.get(*name) == Some(&Departure::Forgotten));
        refused.map_or(Ok(()), |(name, reason)| Err(DeploymentError::from(reason.clone()).at(Address::from(StepKind::Machine(name)))))?;
        Ok(leaving.into_iter().filter(|(name, _)| !stranded.contains_key(name)).collect())
    }

    pub(super) fn allocations(&self, reached: &BTreeMap<Name, Runtime>, emptied: &BTreeMap<&Name, BTreeSet<&str>>) -> Vec<Outcome> {
        let (state, named, dependents) = (self.state, self.operator.environment, self.dependents(emptied));
        let allocated = state.occupied().filter(|address| matches!(address.segments(), [Segment::Machine(_)])).cloned().collect::<BTreeSet<_>>();
        let known = named.machines.iter().map(|machine| Address::from(&machine.id)).chain(self.retiring.keys().cloned());
        let known = known.chain(self.departing.keys().map(|name| StepKind::Machine(name).into())).collect::<BTreeSet<_>>();
        let entered = state.former_machines(named).map(|machine| &machine.id).filter(|machine| state.is_occupied(machine)).map(Address::from).collect::<BTreeSet<_>>();
        let dropped = chain!(allocated.iter().cloned(), state.hosts.keys().map(Address::from), dependents.keys().cloned()).filter(|machine| !known.contains(machine)).collect::<BTreeSet<_>>();
        let dropped = dropped.into_iter().map(|machine| {
            let reason = match (state.removable(&machine), dependents.get(&machine)) {
                (Some(ObjectReference { identity, owner: Some(_), .. }), _) =>
                    Reason::Blocked(format!("the definition dropped it and its server {} stays. List it in `retireMachines` for `destroy` to retire it", identity.id)),
                (None, _) if allocated.contains(&machine) =>
                    Reason::Blocked("the definition dropped it and the order of its server has no result yet. Declare it again for `apply` to settle the order".to_owned()),
                (_, Some(moving)) if moving.iter().all(|dependent| dependent.kind() != Kind::Instance && self.declares(dependent)) => Reason::Moving(moving.clone()),
                _ if let Some(stranding) = self.stranding(&machine, |name| self.departing.contains_key(name)) => stranding,
                _ if entered.contains(&machine) => Reason::Stated("the definition dropped it, and routes still lead over it. Run `apply` first, which withdraws them there".to_owned()),
                (_, Some(staying)) => {
                    let next = "Declare it again to move or delete them, or forget its data with `destroy --delete`";
                    Reason::Blocked(format!("the definition dropped it while it holds {}. {next}", staying.iter().format(", ")))
                }
                (_, None) => Reason::Stated("the definition dropped it, so nothing on it was read. Declare it again to remove what still runs there".to_owned()),
            };
            Outcome::kept(machine, reason)
        });
        let declared = reached.keys().filter(|name| !self.empties(name)).map(|name| Outcome::kept(Address::from(StepKind::Machine(name)), Reason::Declared));
        declared.chain(dropped).collect()
    }

    fn dependents(&self, emptied: &BTreeMap<&Name, BTreeSet<&str>>) -> BTreeMap<Address, BTreeSet<Address>> {
        let state = self.state;
        let stored = state.services.instances.iter().flat_map(|(name, instance)| state.service_volumes(name).map(move |volume| (name, instance, volume)));
        let stored = stored.filter_map(|(name, instance, volume)| {
            let on = volume.machine()?;
            emptied.get(on).is_none_or(|removed| !removed.contains(volume.name())).then(|| (Address::from(StepKind::Machine(on)), [instance.address(name)]))
        });
        grouped(running(state).map(|(on, program)| (Address::from(on), [program])).chain(stored))
    }
}

// --- [OBSERVATION]

impl Survey<'_> {
    pub(super) async fn reach(&self) -> (BTreeMap<Name, Runtime>, BTreeMap<Name, ServiceManager>, Vec<(Address, Result<Effect, DeploymentError>)>) {
        let (operator, recorded) = (self.operator, self.as_recorded());
        let open = async |machine: &Machine| {
            let name = machine.id.name();
            if !self.empties(name) {
                let access = operator.access(machine, self.state).await;
                let access = access.map_err(|error| if error.only().and_then(ProviderError::refusal) == Some(Refusal::Absent) { Reason::Vanished.into() } else { error })?;
                let docker = operator.engine(&access.connected(name)?)?;
                let live = async { if self.clears(name) { Ok(BTreeSet::new()) } else { live_endpoints(&docker, &operator.entrance()).await } };
                return Ok((None, Some(Runtime::read(docker.clone(), live).await?)));
            }
            let client = recorded.open(machine, self.state.into()).await?;
            let host = zirbana_machine::Machine::from(client.clone());
            let runtime = match Runtime::read(recorded.engine(&client)?, ready(Ok(BTreeSet::new()))).await {
                Ok(runtime) => Some(runtime),
                Err(_) if is_docker_absent(&host).await? => None,
                Err(error) => return Err(error),
            };
            Ok::<_, DeploymentError>((Some(services_on(host).await?), runtime))
        };
        let machines = operator.environment.machines.iter().chain(self.emptied_machines());
        let read = each(machines, operator.run.parallel, async |machine| ((self.empties(machine.id.name()), &machine.id), open(machine).await)).await;
        let is_unread = read.iter().any(|((is_emptied, _), read)| !is_emptied && read.as_ref().is_err_and(|error| error.only() != Some(&Reason::Vanished)));
        let engines = grouped::<_, _, BTreeSet<_>>(read.iter().filter_map(|(machine, read)| Some((read.as_ref().ok()?.1.as_ref()?.engine.clone(), [*machine]))));
        let forgotten = |address: Address| (address.clone(), Ok(Effect::Forgotten(Forgotten::Machine(address))));

        let (read, settled): (Vec<_>, Vec<_>) = read.into_iter().partition_map(|(place @ (is_emptied, machine), read)| {
            let (address, name) = (Address::from(machine), machine.name());
            let same =
                engines.values().filter(|places| places.contains(&place)).flatten().filter(|other| **other != place && (!other.0 || **other < place)).map(|(_, other)| other).collect::<Vec<_>>();
            let refused = match read {
                Ok(_) if is_emptied && is_unread => unread(name, &refusal("a machine of the definition did not answer, and it can be the same server")),
                Ok((services, runtime)) if same.is_empty() => return Either::Left((services.map(|services| (name.clone(), services)), runtime.map(|runtime| (name.clone(), runtime)))),
                Ok(_) if !is_emptied => refusal(format!("it and {} are one Docker engine. Keep one of them in `machines`", same.iter().format(", "))),
                Ok(_) => match data_on(self.state, self.state.volumes.stored_on(name)) {
                    data if data.is_empty() => return Either::Right(forgotten(address)),
                    data => Reason::Data(data).into(),
                },
                Err(error) if is_emptied => unread(name, &error),
                Err(error) => error,
            };
            Either::Right((address, Err(refused)))
        });
        let (services, runtimes): (Vec<_>, Vec<_>) = read.into_iter().unzip();
        let forgotten = self.departing.keys().filter(|name| self.forgets(name)).map(|name| forgotten(StepKind::Machine(name).into()));
        (runtimes.into_iter().flatten().collect(), services.into_iter().flatten().collect(), forgotten.chain(settled).collect())
    }

    pub(super) async fn emptying(
        &self,
        opened: &BTreeMap<Name, ServiceManager>,
        hosts: Hosts<'_>,
        kept: &[Outcome],
        emptied: &BTreeMap<&Name, BTreeSet<&str>>,
    ) -> Vec<(Address, Result<Effect, DeploymentError>)> {
        let state = self.state;
        let review = async |name: &Name, services: &ServiceManager| {
            let is_here = |target: &Target| matches!(target, Target::Container { machine, .. } | Target::Network { machine, .. } if machine.name() == name);
            let mut staying = kept.iter().map(|outcome| &outcome.target).filter(|target| is_here(target)).peekable();
            staying.peek().is_none().ok_or_else(|| Reason::Stated(format!("{} stays, and with it the units, the engine and Docker", staying.format(", "))))?;
            state.mounted_elsewhere(name, |client| self.departing.contains_key(client)).map_or(Ok(()), |served| Err(Reason::Stated(served)))?;
            let leaving = hosts.leaving.iter().filter(|(target, _)| is_here(target));
            let gone = leaving.clone().filter_map(|(target, _)| target.id()).collect();
            let mounted = state.volumes.on(name).filter(|volume| volume.shared_filesystem().is_some()).map(VolumeEntry::name);
            let discarded = leaving.filter_map(|(_, effect)| if let Effect::Container { volumes, .. } = effect { Some(volumes) } else { None }).flatten().map(String::as_str);
            let removed = chain!(discarded, emptied.get(name).into_iter().flatten().copied(), mounted).collect::<BTreeSet<_>>();
            let stored = data_on(state, state.volumes.stored_on(name).filter(|volume| !removed.contains(volume.name())));
            let observing = async {
                let accounts = state.enrollments(name).filter(|enrollment| enrollment.request.address.is_none());
                DeploymentError::settled::<_, Vec<_>>(accounts.map(async |enrollment| Ok(self.operator.accounts.mesh(&enrollment.request.mesh).await?))).await?;
                let inventory = hosts.machines.get(name).map(|runtime| runtime.storage.get_or_try_init(|| Inventory::read(&runtime.docker)));
                let engine = Uninstall::observe(services, &self.operator.project, OptionFuture::from(inventory).await.transpose()?, (&gone, &removed)).await?;
                Ok::<_, DeploymentError>((engine, self.settings(name, services).await?))
            };
            let (engine, settings) = observing.await.map_err(|error| unread(name, &error))?;
            let is_done = engine.is_done() && settings.is_empty();
            (!is_done || stored.is_empty()).then_some(Effect::Host { engine, settings }).ok_or_else(|| DeploymentError::from(Reason::Data(stored)))
        };
        join_all(opened.iter().map(async |(name, services)| (StepKind::Machine(name).into(), review(name, services).await))).await
    }

    async fn settings(&self, name: &Name, services: &ServiceManager) -> Result<BTreeSet<HostSetting>, DeploymentError> {
        let (state, project) = (self.state, &self.operator.project);
        let installed = Firewall::observe(&services.machine).await?;
        let is_held = |owner| installed.as_ref().is_some_and(|installed| installed.owners.policy(owner).is_some());
        let is_guarded = state.ruled(project, name).into_values().any(|(owner, policy)| *policy != Policy::NONE || is_held(owner));
        let profiles = [owner(project).simple().to_string(), forwarding(project)];
        let tuned = profiles.iter().map(async |profile| Ok(sysctl::observe(&services.machine, profile, []).await?.profile.is_some()));
        let is_tuned = DeploymentError::settled::<_, Vec<_>>(tuned).await?.contains(&true);
        let settings = [
            (HostSetting::Mounts, state.mounts_on(name).next().is_some()),
            (HostSetting::Exports, state.exports_on(name).next().is_some()),
            (HostSetting::Firewall, is_guarded),
            (HostSetting::Sysctls, is_tuned),
        ];
        Ok(settings.into_iter().filter_map(|(setting, is_left)| is_left.then_some(setting)).collect())
    }
}

pub(super) fn running(state: &Snapshot) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, Address)> {
    let programs = state.live().filter(|(_, request)| matches!(request.work, Work::Container(_) | Work::Daemon(_)));
    let programs = programs.filter_map(|(address, request)| Some((request.work.machines().next()?, address.clone())));
    programs.chain(state.copies().filter_map(|(process, _, member)| Some((member.on.try_as_machine_ref()?, process.owner()))))
}

fn unread(name: &Name, error: &DeploymentError) -> DeploymentError {
    let address = Address::from(StepKind::Machine(name));
    let reason = format!("the definition dropped it, and it was not read: {error}. Run `destroy` once it answers, or forget it with `--delete {address}`");
    Reason::Unnamed(reason).into()
}

async fn is_docker_absent(host: &zirbana_machine::Machine) -> Result<bool, DeploymentError> {
    Ok(match Installation::observe(host).await? {
        Installation { release: None, daemon: DaemonState::Stopped, cli, .. } => !cli || is_partly_removed(host, &EngineHome::System.path(Location::DockerReceipt)).await?,
        Installation { .. } => false,
    })
}

// --- [REMOVAL]

impl Removing<'_> {
    pub(super) async fn stop(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let address = &step.change.address;
        let (_, runtime) = self.host(address)?;
        let machine = &runtime.docker.host().machine;
        (!machine.is_local()).ok_or_else(|| refusal("the supervisor of its machine has no SSH connection"))?;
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
        let name = step.change.address.on_machine().0.ok_or_else(|| self.plan.changed(&step.change.address))?;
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
        });
        Ok(forgetting.await?)
    }

    async fn clean(&self, step: &Step<'_, Infrastructure, DeploymentError>, machine: &Machine, engine: &Uninstall, settings: &BTreeSet<HostSetting>) -> Result<Client, DeploymentError> {
        let (claimed, name, within) = (&self.claimed, machine.id.name(), operation_timeout(&step.change.address));
        let (state, project) = (claimed.state(), &claimed.project);
        let runtime = self.machines.get(name);
        let client = claimed.open(machine, (&*state).into()).await?;
        let host = zirbana_machine::Machine::from(client.clone());
        let services = services_on(host.clone()).await?;
        let changed = || self.plan.changed(&machine.id);
        let docker = match runtime {
            Some(runtime) => Some(runtime.current().await?),
            None if is_docker_absent(&host).await? => None,
            None => return Err(changed()),
        };
        if settings.contains(&HostSetting::Mounts) {
            step.perform(shared::leave(&state, name, &host, docker, state.volumes.on(name))).await??;
        }
        step.perform(Box::pin(engine.complete(claimed, &services, docker, within / 2, changed))).await??;
        for setting in settings {
            match setting {
                HostSetting::Mounts => step.perform(mounts::release(&host, state.mounts_on(name), within / 2)).await??,
                HostSetting::Exports => step.perform(exports::withdraw(&host, state.exports_on(name), within)).await??,
                HostSetting::Firewall => step.perform(Box::pin(claimed.clear_host(machine, &host))).await??,
                HostSetting::Sysctls => {
                    step.perform(sysctl::reconcile(&host, &owner(project).simple().to_string(), &BTreeMap::new())).await??;
                    step.perform(zirbana_machine::forwarding::reconcile(&host, &forwarding(project), [])).await??;
                }
            }
        }
        Ok(client)
    }
}
