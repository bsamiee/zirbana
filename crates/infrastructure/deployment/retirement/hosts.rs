use core::{fmt, future::ready, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{OptionFuture, join, join_all};
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};
use zirbana::errors::grouped;
use zirbana::machine::{Machine, Reach};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::{daemon::HostDuty, names::Name};
use zirbana_accounts::ObjectReference;
use zirbana_docker::Host;
use zirbana_firewall::{Change, Firewall};
use zirbana_machine::docker::{Daemon, GROUP, Installation, is_partly_removed};
use zirbana_machine::sysctl;
use zirbana_provisioning::execution::Step;
use zirbana_service_manager::ServiceManager;
use zirbana_state::StateFailure;

use super::report::{Effect, Outcome, Reason, Target};
use super::selection::Inputs;
use super::workloads::{ContainerRemoval, Runtime};
use super::{Difference, RemovalError, Removing};
use crate::DeploymentError;
use crate::changes::{machine_address, operation_timeout};
use crate::containers::volumes::shared;
use crate::errors::both;
use crate::host::ownership::{forwarding, owner};
use crate::host::paths::{EngineHome, Location};
use crate::machines::configuration;
use crate::machines::daemons::{ProjectServices, manager};
use crate::machines::filesystems;
use crate::machines::filesystems::exports;
use crate::machines::removal::{Inventory, Uninstall};
use crate::network::stop_forwarding;
use crate::state::Snapshot;
use crate::state::volumes::VolumeEntry;
use crate::state::work::{Infrastructure, Work};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum HostSetting {
    #[display("mounts of shared filesystems")]
    Mounts,
    #[display("NFS exports")]
    Exports,
    #[display("firewall rules")]
    Firewall,
    #[display("kernel settings at boot")]
    Sysctls,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct HostCleanup {
    pub engine: Uninstall,
    pub settings: BTreeSet<HostSetting>,
}

impl HostCleanup {
    fn is_done(&self) -> bool { self.engine.is_done() && self.settings.is_empty() }

    pub(super) fn is_confirmed(&self, current: &Self) -> bool { current.settings.is_subset(&self.settings) && self.engine.is_confirmed(&current.engine) }
}

impl fmt::Display for HostCleanup {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.engine.fmt(out)?;
        self.settings.iter().try_for_each(|setting| write!(out, ". Remove this environment's {setting}"))
    }
}

pub(super) struct Departure {
    pub(super) services: BTreeMap<Name, ServiceManager>,
    pub(super) runtimes: BTreeMap<Name, Runtime>,
    pub(super) settled: Vec<Result<(Target, Effect), Outcome>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SELECTION]

impl Inputs<'_> {
    pub(super) fn departed(&self, data: &BTreeSet<Address>) -> Result<(BTreeSet<Name>, BTreeSet<Name>), DeploymentError> {
        let state = &self.state;
        let dependents = Self::dependents(state, &BTreeMap::new());
        let is_needed =
            |dependent: &Address| self.declares(dependent) || self.protection(state, dependent).is_some_and(|reason| dependent.kind() != Kind::Instance || matches!(reason, Reason::Granted { .. }));
        let is_forgotten = |machine: &&Machine| {
            matches!(machine.reach(), Reach::Direct(..))
                && state.hosts.contains_key(machine.id.name())
                && self.named.machines.iter().all(|other| other.id != machine.id)
                && data.contains(&Address::from(&machine.id))
        };
        let forgotten = self.recorded.machines.iter().filter(is_forgotten).map(|machine| machine.id.name().clone()).collect::<BTreeSet<_>>();
        let granted = forgotten.iter().filter_map(|name| self.protection(state, &machine_address(name, None))).find(|reason| matches!(reason, Reason::Granted { .. }));
        granted.map_or(Ok(()), |reason| Err(RemovalError::refused(reason.to_string())))?;
        let stored = forgotten.iter().flat_map(|machine| state.volumes.on(machine)).map(VolumeEntry::owner);
        let protection = stored.filter(|owner| matches!(owner.kind(), Kind::Container | Kind::Process)).find_map(|owner| self.protection(state, &owner));
        protection.map_or(Ok(()), |reason| Err(RemovalError::refused(reason.to_string())))?;
        let is_free = |machine: &&Machine| !forgotten.contains(machine.id.name()) && !dependents.get(&Address::from(&machine.id)).is_some_and(|dependents| dependents.iter().any(is_needed));
        let former = state.former(self.named).filter(is_free).filter(|machine| !state.is_occupied(&machine.id)).map(|machine| machine.id.name().clone()).collect::<BTreeSet<_>>();
        let is_leaving = |name: &Name| forgotten.contains(name) || former.contains(name);
        forgotten.iter().map(|name| machine_address(name, None)).try_for_each(|address| {
            let stranding = self.stranding(&address, is_leaving);
            stranding.map_or(Ok(()), |reason| Err(DeploymentError::from(RemovalError::refused(reason.to_string())).at(address)))
        })?;
        let former = former.iter().filter(|name| self.stranding(&machine_address(name, None), is_leaving).is_none()).cloned().collect();
        Ok((forgotten, former))
    }

    pub(super) fn behind(&self, jump: &Address) -> impl Iterator<Item = &Machine> {
        let machines = &self.recorded.machines;
        let hop = |machine: &&Machine| machines.iter().find(|hop| machine.connection.jump.as_ref() == Some(&hop.id));
        let is_enrolled = |machine: &&Machine| self.state.hosts.contains_key(machine.id.name()) && self.named.machines.iter().all(|declared| declared.id != machine.id);
        machines.iter().filter(is_enrolled).filter(move |machine| iter::successors(hop(machine), hop).any(|hop| Address::from(&hop.id) == *jump))
    }

    pub(super) fn stranding(&self, jump: &Address, is_leaving: impl Fn(&Name) -> bool) -> Option<Reason> {
        let retiring = self.retiring();
        self.crossed(jump, |machine| !is_leaving(machine.name()) && !retiring.contains(&Address::from(machine)))
    }

    pub(super) fn crossed(&self, jump: &Address, stays: impl Fn(&Id<{ Kind::Machine }>) -> bool) -> Option<Reason> {
        let staying = self.behind(jump).map(|machine| &machine.id).filter(|machine| stays(machine)).map(Address::from).collect::<BTreeSet<_>>();
        (!staying.is_empty()).then_some(Reason::Crossed(staying))
    }

    pub(super) fn is_leaving(&self, machine: &Name) -> bool { self.former.contains(machine) || self.forgotten.contains(machine) }

    fn dependents(state: &Snapshot, emptied: &BTreeMap<&Name, BTreeSet<&str>>) -> BTreeMap<Address, BTreeSet<Address>> {
        let live = state.records.iter().flat_map(|(address, record)| record.live().map(move |request| (address, request)));
        let assigned = live.filter_map(|(address, request)| match address.segments() {
            [Segment::App(_), Segment::Release] => None,
            _ => machine_of(&request.work).map(|on| (on.into(), [address.clone()])),
        });
        let copied = state.copies().filter_map(|(owner, on, _)| Some((Address::from(on.try_as_machine_ref()?), [Address::from(owner.root().clone())])));
        let stored = state.services.instances.iter().flat_map(|(name, instance)| state.service_volumes(name).map(move |volume| (name, instance, volume)));
        let stored = stored.filter_map(|(name, instance, volume)| {
            let on = volume.machine()?;
            emptied.get(on).is_none_or(|removed| !removed.contains(volume.name())).then(|| (machine_address(on, None), [instance.address(name)]))
        });
        grouped(assigned.chain(copied).chain(stored))
    }

    pub(super) fn allocations(&self, state: &Snapshot, reached: &BTreeMap<Name, Runtime>, emptied: &BTreeMap<&Name, BTreeSet<&str>>) -> Vec<Outcome> {
        let dependents = Self::dependents(state, emptied);
        let allocated = state.records.iter().filter(|(address, record)| !record.is_vacant() && matches!(address.segments(), [Segment::Machine(_)]));
        let allocated = allocated.map(|(address, _)| address.clone()).collect::<BTreeSet<_>>();
        let enrolled = state.hosts.keys().map(Address::from).collect::<BTreeSet<_>>();
        let known = self.named.machines.iter().map(|machine| Address::from(&machine.id)).chain(self.retiring());
        let known = known.chain(self.former.iter().chain(&self.forgotten).map(|name| machine_address(name, None))).collect::<BTreeSet<_>>();
        let is_entered = |address: &Address| state.former(self.named).any(|machine| Address::from(&machine.id) == *address && state.is_occupied(&machine.id));
        let dropped = allocated.iter().chain(&enrolled).chain(dependents.keys()).filter(|machine| !known.contains(*machine)).collect::<BTreeSet<_>>();
        let dropped = dropped.into_iter().map(|machine| {
            let reason = match (state.removable(machine), dependents.get(machine)) {
                (Some(ObjectReference { identity, owner: Some(_), .. }), _) => Reason::Unretired(identity.id.clone()),
                (None, _) if allocated.contains(machine) => Reason::Ordered,
                (_, Some(moving)) if moving.iter().all(|dependent| dependent.kind() != Kind::Instance && self.declares(dependent)) => Reason::Moving(moving.clone()),
                _ if let Some(stranding) = self.stranding(machine, |name| self.is_leaving(name)) => stranding,
                _ if is_entered(machine) => Reason::Stated("the definition dropped it, and routes still lead over it. Run `apply` first, which withdraws them there".to_owned()),
                (_, Some(staying)) => Reason::Holding(staying.clone()),
                (_, None) => Reason::Undeclared,
            };
            Outcome::kept(machine.clone(), reason)
        });
        reached.keys().filter(|name| !self.former.contains(*name)).map(|name| Outcome::kept(machine_address(name, None), Reason::Declared)).chain(dropped).collect()
    }

    // --- [OBSERVATION]

    pub(super) async fn depart(&self, state: &Snapshot, reached: &BTreeMap<Name, Runtime>, is_unread: bool, bound: NonZero<usize>) -> Departure {
        let connections = self.operator.connections(&self.recorded);
        let open = async |machine: &Machine| {
            (!is_unread).ok_or_else(|| RemovalError::refused("a machine of the definition did not answer, and it can be the same server"))?;
            let client = connections.open(machine, state.into()).await?;
            let host = zirbana_machine::Machine::from(client.clone());
            let runtime = match Runtime::read(self.operator.engine(&client)?, &self.operator.project, ready(Ok(BTreeSet::new())), bound).await {
                Ok(runtime) => Some(runtime),
                Err(_) if is_docker_absent(&host).await? => None,
                Err(error) => return Err(error),
            };
            let home = host.home().await?;
            Ok::<_, DeploymentError>((manager(host, &home), runtime))
        };
        let opened = stream::iter(self.departing()).map(async |machine| (machine.id.name(), open(machine).await)).buffered(bound.get()).collect::<Vec<_>>().await;
        let (read, lost): (Vec<_>, Vec<_>) = opened.into_iter().partition_map(|(name, opened)| match opened {
            Ok((services, runtime)) => Either::Left((name.clone(), services, runtime)),
            Err(error) => Either::Right(Err(unread(name, error))),
        });
        let engines = read.iter().filter_map(|(name, _, runtime)| Some((name.clone(), runtime.as_ref()?.engine.clone()))).collect::<Vec<_>>();
        let is_known = |name: &Name, engine: &str| reached.values().any(|runtime| runtime.engine == engine) || engines.iter().any(|(other, known)| known == engine && other < name);
        let (known, separate): (Vec<_>, Vec<_>) = read.into_iter().partition(|(name, _, runtime)| runtime.as_ref().is_some_and(|runtime| is_known(name, &runtime.engine)));
        let shared = known.iter().map(|(name, ..)| {
            let data = state.volumes.stored_on(name).map(VolumeEntry::owner).collect::<BTreeSet<_>>();
            data.is_empty().then(|| abandoned(name)).ok_or_else(|| Outcome::kept(machine_address(name, None), Reason::Data(data)))
        });
        let settled = self.forgotten.iter().map(|name| Ok(abandoned(name))).chain(shared).chain(lost).collect();
        let (services, runtimes): (BTreeMap<_, _>, Vec<_>) = separate.into_iter().map(|(name, services, runtime)| ((name.clone(), services), runtime.map(|runtime| (name, runtime)))).unzip();
        Departure { services, runtimes: runtimes.into_iter().flatten().collect(), settled }
    }

    pub(super) async fn emptying(
        &self,
        state: &Snapshot,
        (hosts, machines): (&BTreeMap<Name, ServiceManager>, &BTreeMap<Name, Runtime>),
        leaving: &[(Target, Effect)],
        kept: &[Outcome],
        emptied: &BTreeMap<&Name, BTreeSet<&str>>,
    ) -> Vec<Result<(Target, Effect), Outcome>> {
        let reviewing = hosts.iter().map(async |(name, services)| {
            let address = machine_address(name, None);
            let is_here = |target: &Target| matches!(target, Target::Container { machine, .. } | Target::Network { machine, .. } if machine.name() == name);
            let mut staying = kept.iter().map(|outcome| &outcome.target).filter(|target| is_here(target)).peekable();
            staying.peek().is_none().ok_or_else(|| Outcome::kept(address.clone(), Reason::Stated(format!("{} stays, and with it the units, the engine and Docker", staying.format(", ")))))?;
            let containers = leaving.iter().filter(|(target, _)| is_here(target)).filter_map(|(target, effect)| match (target, effect) {
                (Target::Container { id, .. }, Effect::Container(ContainerRemoval { volumes, .. })) => Some((id, volumes)),
                _ => None,
            });
            let served = exports::mounted_elsewhere(state, name, |client| self.is_leaving(client));
            served.map_or(Ok(()), |served| Err(Outcome::kept(address.clone(), Reason::Stated(served))))?;
            let runtime = machines.get(name);
            let gone = containers.clone().map(|(id, _)| id.as_str()).collect();
            let mounted = state.volumes.on(name).filter(|volume| volume.shared_filesystem().is_some()).map(VolumeEntry::name);
            let removed = containers.flat_map(|(_, volumes)| volumes).map(String::as_str).chain(emptied.get(name).into_iter().flatten().copied()).chain(mounted).collect::<BTreeSet<_>>();
            let stored = state.volumes.stored_on(name).filter(|volume| !removed.contains(volume.name())).map(VolumeEntry::owner);
            let stored = stored.flat_map(|owner| match state.services.server(&owner) {
                Some((service, instance)) => instance.data(service),
                None => BTreeSet::from([owner]),
            });
            let stored = stored.collect::<BTreeSet<_>>();
            let observing = async {
                let inventory = runtime.map(|runtime| runtime.storage.get_or_try_init(|| Inventory::read(&runtime.docker)));
                Uninstall::observe(services, &self.operator.project, OptionFuture::from(inventory).await.transpose()?, (&gone, &removed)).await
            };
            let observed = observing.await.map_err(|error| unread(name, error))?;
            let cleanup = self.cleanup(state, name, services, observed).await.map_err(|error| unread(name, error))?;
            match cleanup {
                cleanup if cleanup.is_done() && !stored.is_empty() => Err(Outcome::kept(address, Reason::Data(stored))),
                cleanup => Ok((address.into(), Effect::Host(cleanup))),
            }
        });
        join_all(reviewing).await
    }

    async fn cleanup(&self, state: &Snapshot, name: &Name, services: &ServiceManager, engine: Uninstall) -> Result<HostCleanup, DeploymentError> {
        let managed = configuration::managed(state, name);
        let forwards = state.record(&machine_address(name, Some(Segment::Forwarding))).is_some();
        let profiles = [managed.profile.then(|| owner(&self.operator.project).simple().to_string()), forwards.then(|| forwarding(&self.operator.project))];
        let owners = configuration::firewall_owners(state, &self.operator.project, name);
        let mounts = filesystems::mounts::standing(state, name).next().map(|_| HostSetting::Mounts);
        let rules = async {
            let installed = OptionFuture::from(owners.first().map(|_| Firewall::observe(&services.machine))).await.transpose()?.flatten();
            Ok(installed.filter(|installed| owners.iter().any(|&owner| installed.owners.policies(owner).is_some())).map(|_| HostSetting::Firewall))
        };
        let sysctls = join_all(profiles.into_iter().flatten().map(async |profile| Ok(sysctl::observe(&services.machine, &profile, []).await?.profile)));
        let (rules, sysctls) = join(rules, sysctls).await;
        let (rules, sysctls) = both(rules, sysctls.into_iter().collect::<Result<Vec<_>, DeploymentError>>())?;
        let sysctls = sysctls.into_iter().flatten().next().map(|_| HostSetting::Sysctls);
        let served = exports::serves(state, name).then_some(HostSetting::Exports);
        Ok(HostCleanup { engine, settings: mounts.into_iter().chain(served).chain(rules).chain(sysctls).collect() })
    }
}

pub(super) fn machine_of(work: &Work) -> Option<&Id<{ Kind::Machine }>> {
    match work {
        Work::Container(container) => container.on.as_ref()?.try_as_machine_ref(),
        Work::Daemon(daemon) => daemon.on.as_ref(),
        _ => None,
    }
}

fn abandoned(name: &Name) -> (Target, Effect) {
    let address = machine_address(name, None);
    (address.clone().into(), Effect::Abandoned(address))
}

fn unread(name: &Name, error: DeploymentError) -> Outcome {
    let address = machine_address(name, None);
    let reason = format!("the definition dropped it, and it was not read: {}. Run `destroy` once it answers, or forget it with `--delete {address}`", Report::new(error));
    Outcome::kept(address, Reason::Unnamed(reason))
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
        self.reviewed(address)?;
        let Host::Ssh(connection) = self.runtime(address)?.docker.host() else {
            return Err(RemovalError::refused("the supervisor of its machine has no SSH connection").into());
        };
        let machine = zirbana_machine::Machine::from(connection.clone());
        let home = machine.home().await?;
        let state = self.claim.state();
        let is_included = |daemon: &Id<{ Kind::Daemon }>| match address.segments() {
            [_, Segment::Daemon(timer)] => daemon.name() == timer,
            _ => HostDuty::try_from(daemon.name()) != Ok(HostDuty::Backup) && self.inputs.protection(&state, &daemon.into()).is_none(),
        };
        step.admit().await?;
        ProjectServices::new(manager(machine, &home), self.connections.project, None, None, self.bound).reconcile(&[], &is_included, None).await
    }

    pub(super) async fn empty(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let address = &step.change.address;
        let machine = self.inputs.recorded.machines.iter().find(|machine| Address::from(&machine.id) == *address).ok_or_else(|| self.plan.stale(Difference::Observed))?;
        let name = machine.id.name();
        if let Effect::Host(cleanup) = self.reviewed(address)? {
            self.clean(step, machine, cleanup).await?;
        }
        let client = if matches!(self.reviewed(address)?, Effect::Host(_)) { Some(self.connections.client(machine, &self.claim.state()).await?) } else { None };
        let leaving = self.inputs.leaving();
        self.connections.leave_meshes(self.claim, name, client.as_ref(), |member| leaving.contains(member)).await?;
        let is_forgotten = self.inputs.forgotten.contains(name);
        let forgetting = self.claim.update(|draft| {
            if is_forgotten || draft.volumes.stored_on(name).next().is_none() {
                draft.forget_machine(name);
                draft.forget_operated(name);
            }
            Ok::<_, StateFailure>(())
        });
        Ok(forgetting.await?)
    }

    async fn clean(&self, step: &Step<'_, Infrastructure, DeploymentError>, machine: &Machine, HostCleanup { engine, settings }: &HostCleanup) -> Result<(), DeploymentError> {
        let address = &step.change.address;
        let (claim, project) = (self.claim, self.connections.project);
        let state = claim.state();
        let runtime = self.machines.contains_key(machine.id.name()).then(|| self.runtime(address)).transpose()?;
        let host = zirbana_machine::Machine::from(self.connections.open(machine, (&*state).into()).await?);
        let services = manager(host.clone(), &host.home().await?);
        let docker = match runtime {
            Some(runtime) => Some(runtime.current().await?),
            None if is_docker_absent(&host).await? => None,
            None => return Err(self.plan.stale(Difference::Observed).into()),
        };
        step.admit().await?;
        if settings.contains(&HostSetting::Mounts) {
            step.bounded(shared::leave(&state, docker, (machine.id.name(), &host))).await??;
        }
        let changed = || DeploymentError::from(self.plan.stale(Difference::Observed));
        step.bounded(Box::pin(engine.complete(changed, &services, project, docker, operation_timeout(address) / 2, self.bound))).await??;
        for setting in settings {
            step.admit().await?;
            match setting {
                HostSetting::Mounts => step.bounded(filesystems::mounts::leave(&state, (machine.id.name(), &host), operation_timeout(address) / 2)).await??,
                HostSetting::Exports => step.bounded(exports::withdraw_served(&state, machine.id.name(), &host, operation_timeout(address))).await??,
                HostSetting::Firewall =>
                    for owner in configuration::firewall_owners(&state, project, machine.id.name()) {
                        step.bounded(Firewall { machine: &host, owner }.reconcile(Change::Remove, operation_timeout(address))).await??;
                    },
                HostSetting::Sysctls => {
                    step.bounded(sysctl::reconcile(&host, &owner(project).simple().to_string(), &BTreeMap::new())).await??;
                    step.bounded(stop_forwarding(&host, project)).await??;
                }
            }
        }
        Ok(())
    }
}
