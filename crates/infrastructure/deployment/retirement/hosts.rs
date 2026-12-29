use core::{fmt, future::ready, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{OptionFuture, join, join_all};
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};
use zirbana::errors::grouped;
use zirbana::machine::{Machine, Reach};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::{daemon::BACKUP, names::Name};
use zirbana_accounts::ObjectReference;
use zirbana_docker::{Docker, Host};
use zirbana_machine::docker::{Daemon, GROUP, Installation};
use zirbana_machine::{firewall, sysctl};
use zirbana_provisioning::execution::Step;
use zirbana_service_manager::ServiceManager;
use zirbana_state::StateFailure;

use super::report::{Effect, Outcome, Reason, Target};
use super::selection::Inputs;
use super::workloads::{ContainerRemoval, Runtime};
use super::{Difference, RemovalError, Removing};
use crate::DeploymentError;
use crate::changes::{machine_address, operation_timeout};
use crate::errors::both;
use crate::host::ownership::owner;
use crate::machines::configuration;
use crate::machines::daemons::{manager, service_prefix, supervise};
use crate::machines::removal::Uninstall;
use crate::network::ingress::occupied;
use crate::state::Snapshot;
use crate::state::release::Running;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum HostSetting {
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
    pub(super) fn departed(&self, data: &BTreeSet<String>) -> Result<(BTreeSet<Name>, BTreeSet<Name>), DeploymentError> {
        let state = &self.state;
        let dependents = Self::dependents(state, &BTreeMap::new())?;
        let is_needed =
            |dependent: &Address| self.declares(dependent) || self.protection(state, dependent).is_some_and(|reason| dependent.kind() != Kind::Instance || matches!(reason, Reason::Granted { .. }));
        let is_forgotten = |machine: &&Machine| {
            matches!(machine.reach(), Reach::Direct(..))
                && state.hosts.contains_key(machine.id.name())
                && self.named.machines.iter().all(|other| other.id != machine.id)
                && data.contains(&Address::from(&machine.id).to_string())
        };
        let forgotten = self.recorded.machines.iter().filter(is_forgotten).map(|machine| machine.id.name().clone()).collect::<BTreeSet<_>>();
        let granted = forgotten.iter().filter_map(|name| self.protection(state, &machine_address(name, None))).find(|reason| matches!(reason, Reason::Granted { .. }));
        granted.map_or(Ok(()), |reason| Err(RemovalError::refused(reason.to_string())))?;
        let protection =
            forgotten.iter().flat_map(|machine| state.volumes.on(machine)).filter(|owner| matches!(owner.kind(), Kind::Container | Kind::Process)).find_map(|owner| self.protection(state, owner));
        protection.map_or(Ok(()), |reason| Err(RemovalError::refused(reason.to_string())))?;
        let is_free = |machine: &&Machine| !forgotten.contains(machine.id.name()) && !dependents.get(&Address::from(&machine.id)).is_some_and(|dependents| dependents.iter().any(is_needed));
        let former = state.former(self.named).filter(is_free).map(|machine| Ok::<_, DeploymentError>((!occupied(state, &machine.id)?).then(|| machine.id.name().clone())));
        let former = former.filter_map(Result::transpose).collect::<Result<_, _>>()?;
        Ok((forgotten, former))
    }

    fn dependents(state: &Snapshot, emptied: &BTreeMap<&Name, BTreeSet<&str>>) -> Result<BTreeMap<Address, BTreeSet<Address>>, DeploymentError> {
        let live = state.records.iter().flat_map(|(address, record)| record.live().map(move |request| (address, request)));
        let assigned = live.map(|(address, request)| {
            Ok::<_, DeploymentError>(match address.segments() {
                [app @ Segment::App(_), Segment::Release] => {
                    let replicas = Running::read(request)?.into_iter().flat_map(|running| running.containers.into_keys());
                    replicas.filter_map(|replica| Some((machine_address(&replica.machine?, None), [Address::from(app.clone())]))).collect::<Vec<_>>()
                }
                [Segment::Container(_) | Segment::Daemon(_)] => request.work.get("on").and_then(|on| on.as_str()?.parse().ok()).map(|on| (on, [address.clone()])).into_iter().collect(),
                _ => Vec::new(),
            })
        });
        let assigned = assigned.collect::<Result<Vec<_>, _>>()?;
        let stored = state.services.instances.iter().filter_map(|(name, instance)| {
            let (point, retained) = state.service_volume(name)?;
            let on = point.replica.machine.as_ref()?;
            emptied.get(on).is_none_or(|removed| !removed.contains(retained.volume.as_str())).then(|| (machine_address(on, None), [instance.address(name)]))
        });
        Ok(grouped(assigned.into_iter().flatten().chain(stored)))
    }

    pub(super) fn allocations(&self, state: &Snapshot, reached: &BTreeMap<Name, Runtime>, emptied: &BTreeMap<&Name, BTreeSet<&str>>) -> Result<Vec<Outcome>, DeploymentError> {
        let dependents = Self::dependents(state, emptied)?;
        let allocated = state.records.iter().filter(|(address, record)| !record.is_vacant() && matches!(address.segments(), [Segment::Machine(_)]));
        let allocated = allocated.map(|(address, _)| address.clone()).collect::<BTreeSet<_>>();
        let enrolled = state.hosts.keys().map(|name| machine_address(name, None)).collect::<BTreeSet<_>>();
        let known = self.named.machines.iter().map(|machine| Address::from(&machine.id)).chain(self.retiring());
        let known = known.chain(self.former.iter().chain(&self.forgotten).map(|name| machine_address(name, None))).collect::<BTreeSet<_>>();
        let is_entered = |address: &Address| state.former(self.named).find(|machine| Address::from(&machine.id) == *address).map_or(Ok(false), |machine| occupied(state, &machine.id));
        let dropped = allocated.iter().chain(&enrolled).chain(dependents.keys()).filter(|machine| !known.contains(*machine)).collect::<BTreeSet<_>>();
        let dropped = dropped.into_iter().map(|machine| {
            let reason = match (state.removable(machine)?, dependents.get(machine)) {
                (Some(ObjectReference { identity, owner: Some(_), .. }), _) => Reason::Unretired(identity.id),
                (None, _) if allocated.contains(machine) => Reason::Ordered,
                (_, Some(moving)) if moving.iter().all(|dependent| dependent.kind() != Kind::Instance && self.declares(dependent)) => Reason::Moving(moving.clone()),
                _ if is_entered(machine)? => Reason::Stated("the definition dropped it, and routes still lead over it. Run `apply` first, which withdraws them there".to_owned()),
                (_, Some(staying)) => Reason::Holding(staying.clone()),
                (_, None) => Reason::Undeclared,
            };
            Ok(Outcome::kept(machine.clone(), reason))
        });
        reached.keys().filter(|name| !self.former.contains(*name)).map(|name| Ok(Outcome::kept(machine_address(name, None), Reason::Declared))).chain(dropped).collect()
    }

    // --- [OBSERVATION]

    pub(super) async fn depart(&self, state: &Snapshot, reached: &BTreeMap<Name, Runtime>, is_unread: bool, bound: NonZero<usize>) -> Departure {
        let connections = self.operator.connections(&self.recorded);
        let open = async |machine: &Machine| {
            (!is_unread).ok_or_else(|| RemovalError::refused("a machine of the definition did not answer, and it can be the same server"))?;
            let client = connections.open(machine, state.into()).await?;
            let host = zirbana_machine::Machine::from(client.clone());
            let runtime = match Runtime::read(Docker::connect(Host::from(&client))?, &self.operator.project, ready(Ok(BTreeSet::new())), bound).await {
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
            let data = state.volumes.on(name).cloned().collect::<BTreeSet<_>>();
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
            let runtime = machines.get(name);
            let helpers = runtime.into_iter().flat_map(|runtime| &runtime.view.helpers);
            let gone = containers.clone().map(|(id, _)| id).chain(helpers).map(String::as_str).collect();
            let removed = containers.flat_map(|(_, volumes)| volumes).map(String::as_str).chain(emptied.get(name).into_iter().flatten().copied()).collect::<BTreeSet<_>>();
            let stored = state.volumes.0.iter().filter(|(point, retained)| point.replica.machine.as_ref() == Some(name) && !removed.contains(retained.volume.as_str()));
            let stored = stored.flat_map(|(point, _)| {
                let owner = &point.replica.owner;
                state.services.server(owner).map_or_else(|| BTreeSet::from([owner.clone()]), |(service, instance)| instance.data(service))
            });
            let stored = stored.collect::<BTreeSet<_>>();
            let observed = Uninstall::observe(services, &self.operator.project, runtime.map(|runtime| &runtime.docker), (&gone, &removed)).await.map_err(|error| unread(name, error))?;
            let cleanup = self.cleanup(state, name, services, observed).await.map_err(|error| unread(name, error))?;
            match cleanup {
                cleanup if cleanup.is_done() && !stored.is_empty() => Err(Outcome::kept(address, Reason::Data(stored))),
                cleanup => Ok((address.into(), Effect::Host(cleanup))),
            }
        });
        join_all(reviewing).await
    }

    async fn cleanup(&self, state: &Snapshot, name: &Name, services: &ServiceManager, engine: Uninstall) -> Result<HostCleanup, DeploymentError> {
        let managed = configuration::managed(state, name)?;
        let owner = owner(&self.operator.project);
        let profile = owner.simple().to_string();
        let rules = OptionFuture::from(managed.tracks_firewall().then(|| firewall::observe(&services.machine, owner)));
        let sysctls = OptionFuture::from(managed.profile.then(|| sysctl::observe(&services.machine, &profile, [])));
        let (rules, sysctls) = join(rules, sysctls).await;
        let (rules, sysctls) = both(rules.transpose().map_err(DeploymentError::from), sysctls.transpose().map_err(DeploymentError::from))?;
        let rules = rules.flatten().map(|_| HostSetting::Firewall);
        let sysctls = sysctls.filter(|observed| observed.profile.is_some()).map(|_| HostSetting::Sysctls);
        Ok(HostCleanup { engine, settings: rules.into_iter().chain(sysctls).collect() })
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
    Ok(matches!(Installation::observe(host, GROUP).await?, Installation { release: None, cli: false, daemon: Daemon::Stopped, .. }))
}

// --- [REMOVAL]

impl Removing<'_> {
    pub(super) async fn stop(&self, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let address = &step.change.address;
        self.reviewed(address)?;
        let Host::Ssh(connection) = self.runtime(address)?.docker.host() else {
            return Err(RemovalError::refused("the supervisor of its machine has no SSH connection").into());
        };
        let machine = zirbana_machine::Machine::from(connection.clone());
        let home = machine.home().await?;
        let state = self.suppliers.claim.state();
        let is_included = |daemon: &Id<{ Kind::Daemon }>| match address.segments() {
            [_, Segment::Daemon(timer)] => daemon.name() == timer,
            _ => daemon.name().as_ref() != BACKUP && self.inputs.protection(&state, &daemon.into()).is_none(),
        };
        step.admit().await?;
        supervise(&manager(machine, &home), &service_prefix(self.suppliers.connections.project), None, &[], &is_included, self.bound).await
    }

    pub(super) async fn empty(&self, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let address = &step.change.address;
        let machine = self.inputs.recorded.machines.iter().find(|machine| Address::from(&machine.id) == *address).ok_or_else(|| self.plan.stale(Difference::Observed))?;
        let name = machine.id.name();
        if let Effect::Host(cleanup) = self.reviewed(address)? {
            self.clean(step, machine, cleanup).await?;
        }
        let is_forgotten = self.inputs.forgotten.contains(name);
        let forgetting = self.suppliers.claim.update(|draft| {
            if is_forgotten || draft.volumes.on(name).next().is_none() {
                draft.forget_machine(name);
            }
            Ok::<_, StateFailure>(())
        });
        Ok(forgetting.await?)
    }

    async fn clean(&self, step: &Step<'_, Address, DeploymentError>, machine: &Machine, HostCleanup { engine, settings }: &HostCleanup) -> Result<(), DeploymentError> {
        let address = &step.change.address;
        let (claim, project) = (self.suppliers.claim, self.suppliers.connections.project);
        let state = claim.state();
        let runtime = self.machines.contains_key(machine.id.name()).then(|| self.runtime(address)).transpose()?;
        let host = zirbana_machine::Machine::from(self.suppliers.connections.open(machine, (&*state).into()).await?);
        let services = manager(host.clone(), &host.home().await?);
        let docker = match runtime {
            Some(runtime) => Some(runtime.current().await?),
            None if is_docker_absent(&host).await? => None,
            None => return Err(self.plan.stale(Difference::Observed).into()),
        };
        step.admit().await?;
        let changed = || DeploymentError::from(self.plan.stale(Difference::Observed));
        step.bounded(Box::pin(engine.complete(changed, &services, project, docker, operation_timeout(address) / 2, self.bound))).await??;
        for setting in settings {
            step.admit().await?;
            match setting {
                HostSetting::Firewall => {
                    step.bounded(firewall::reconcile(&host, owner(project), firewall::Change::Remove, operation_timeout(address))).await??;
                }
                HostSetting::Sysctls => {
                    step.bounded(sysctl::reconcile(&host, &owner(project).simple().to_string(), &BTreeMap::new())).await??;
                }
            }
        }
        Ok(())
    }
}
