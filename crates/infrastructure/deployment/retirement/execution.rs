use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::nonpoison::Mutex;

use futures::{StreamExt, stream};
use itertools::Itertools;
use tokio::time::sleep;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::{daemon::BACKUP, names::Name};
use zirbana_compute::machines::Removal;
use zirbana_docker::containers::{is_running, labels};
use zirbana_machine::Machine;
use zirbana_machine::mounts::Directory;
use zirbana_provisioning::execution::{Execution, Outputs, Step};
use zirbana_state::StateFailure;

use super::report::{Allocation, Effect, Outcome, ProviderImpact, Reason, Settlement, Stage, Target};
use super::{Applied, Difference, RemovalError, Retirement, Role, Selection, changed, in_use, orders};
use super::{data::Cleared, discovery::Inputs, observation::Runtime};
use crate::ingress::{detach, dns};
use crate::machines::daemons::{manager, service_prefix, supervise};
use crate::ownership::{WorkloadLabel, labelled};
use crate::{
    DeploymentError,
    application::image::discard_unneeded,
    changes::{machine_address, operation_timeout},
};
use crate::{release::Running, suppliers::Suppliers};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Removing<'run> {
    pub(super) plan: &'run Retirement,
    pub(super) inputs: &'run Inputs<'run>,
    pub(super) suppliers: Suppliers<'run>,
    pub(super) machines: &'run BTreeMap<Name, Runtime>,
    pub(super) found: BTreeMap<&'run Target, &'run Effect>,
    pub(super) is_blocked: bool,
    pub(super) bound: NonZero<usize>,
    pub(super) settled: Mutex<BTreeMap<Target, Settlement>>,
}

struct Member<'run> {
    target: &'run Target,
    effect: &'run Effect,
    id: &'run str,
    before: &'run BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Removing<'_> {
    pub(super) async fn perform(&self, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let address = &step.change.address;
        let is_former = matches!(address.segments(), [Segment::Machine(name), ..] if self.inputs.former.contains(name)) && address.kind() != Kind::Order;
        if is_former {
            self.expired(step).await?;
        }
        let performed = match Role::of(address, step.change.part_of.is_some()) {
            Role::Gateway => self.close(address).await,
            Role::Workloads | Role::Services | Role::Networks => Box::pin(self.discard(step)).await,
            Role::Storage => Box::pin(self.storage(step)).await,
            Role::Daemons | Role::Timer => self.stop(address).await,
            Role::Server => Box::pin(self.clear(step)).await,
            Role::Machine if !step.change.recorded => Box::pin(self.empty(step)).await,
            Role::Share => Err(RemovalError::refused("its server still holds what nobody named").into()),
            Role::Order => Box::pin(self.order(step)).await,
            Role::Route | Role::Zone | Role::Machine | Role::Hosted | Role::Object => return Box::pin(self.supply(step)).await,
        };
        performed.map(|()| Outputs::default())
    }

    async fn expired(&self, step: &mut Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        match dns::expiry(&self.suppliers.claim.state(), |_| true)? {
            None => Ok(()),
            Some(left) => Ok(step.idle(sleep(left)).await?),
        }
    }

    // --- [REVIEW]

    fn actions(&self, step: &Address) -> impl Iterator<Item = (&Target, &Effect)> {
        self.plan.actions.iter().filter(move |(target, effect)| changed(target, effect) == *step).map(|(target, effect)| (target, effect))
    }

    fn confirmed(&self, target: &Target, reviewed: &Effect) -> Result<&Effect, RemovalError> {
        self.found.get(target).copied().filter(|found| reviewed.is_confirmed(found)).ok_or_else(|| self.plan.stale(Difference::Observed))
    }

    fn reviewed(&self, step: &Address) -> Result<&Effect, RemovalError> {
        let (target, effect) = self.actions(step).next().ok_or_else(|| self.plan.stale(Difference::Observed))?;
        self.confirmed(target, effect)
    }

    fn runtime(&self, step: &Address) -> Result<&Runtime, RemovalError> {
        let (runtime, reviewed) = step.root().try_as_machine_ref().and_then(|name| self.machines.get(name).zip(self.plan.engines.get(name))).ok_or_else(|| self.plan.stale(Difference::Observed))?;
        (runtime.engine == *reviewed).then_some(runtime).ok_or_else(|| self.plan.stale(Difference::Engine { expected: reviewed.clone(), actual: runtime.engine.clone() }))
    }

    // --- [MACHINES]

    async fn close(&self, step: &Address) -> Result<(), DeploymentError> {
        let runtime = self.runtime(step)?;
        let is_serving = runtime.view.containers.iter().any(|held| labelled(labels(held), WorkloadLabel::Ingress).is_some() && is_running(held));
        match self.inputs.named.machines.iter().find(|machine| Address::from(&machine.id).contains(step)) {
            Some(machine) if is_serving => detach(self.suppliers.connections.project, &runtime.docker, &machine.id, self.suppliers.state).await,
            _ => Ok(()),
        }
    }

    async fn stop(&self, step: &Address) -> Result<(), DeploymentError> {
        self.reviewed(step)?;
        let zirbana_docker::Host::Ssh(connection) = self.runtime(step)?.docker.host() else {
            return Err(RemovalError::refused("the supervisor of its machine has no SSH connection").into());
        };
        let (machine, state) = (Machine::from(connection.clone()), self.suppliers.state);
        let home = machine.home().await?;
        let is_included = |daemon: &Id<{ Kind::Daemon }>| match step.segments() {
            [_, Segment::Daemon(timer)] => daemon.name() == timer,
            _ => daemon.name().as_ref() != BACKUP && self.inputs.protection(state, &daemon.into()).is_none(),
        };
        self.suppliers.claim.admit().await?;
        supervise(&manager(machine, &home), &service_prefix(self.suppliers.connections.project), None, &[], &is_included, self.bound).await
    }

    async fn empty(&self, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let (address, claim, state) = (&step.change.address, self.suppliers.claim, self.suppliers.state);
        let machine = self.inputs.recorded.machines.iter().find(|machine| Address::from(&machine.id) == *address).ok_or_else(|| self.plan.stale(Difference::Observed))?;
        let (name, effect) = (machine.id.name(), self.reviewed(address)?);
        if let Effect::Host(reviewed) = effect {
            let runtime = self.machines.contains_key(name).then(|| self.runtime(address)).transpose()?;
            let host = Machine::from(self.suppliers.connections.open(machine, state.into()).await?);
            let services = manager(host.clone(), &host.home().await?);
            claim.admit().await?;
            let emptying = reviewed.complete(
                || self.plan.stale(Difference::Observed).into(),
                &services,
                self.suppliers.connections.project,
                runtime.map(|runtime| &runtime.docker),
                operation_timeout(address) / 2,
                self.bound,
            );
            step.bounded(Box::pin(emptying)).await??;
            let owner = crate::ownership::owner(self.suppliers.connections.project);
            if machine.upkeep.firewall {
                claim.admit().await?;
                zirbana_machine::firewall::reconcile(&host, owner, zirbana_machine::firewall::Change::Remove, operation_timeout(address)).await?;
            }
            if !machine.upkeep.sysctls.is_empty() {
                claim.admit().await?;
                zirbana_machine::sysctl::reconcile(&host, &owner.simple().to_string(), &BTreeMap::new()).await?;
            }
        }
        let is_forgotten = self.inputs.forgotten.contains(name);
        let forgetting = claim.update(|draft| {
            if is_forgotten || draft.volumes.on(name).next().is_none() {
                draft.forget_machine(name);
            }
            Ok::<_, StateFailure>(())
        });
        Ok(forgetting.await?)
    }

    // --- [CONTAINERS]

    fn members(&self, step: &Address) -> impl Iterator<Item = Member<'_>> {
        self.actions(step).filter_map(|(target, effect)| match (target, effect) {
            (Target::Container { id, .. }, Effect::Container { before, .. }) | (Target::Network { id, .. }, Effect::Network { before }) => Some(Member { target, effect, id, before }),
            _ => None,
        })
    }

    async fn discard(&self, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let runtime = self.runtime(&step.change.address)?;
        let ids = self.members(&step.change.address).map(|member| member.id).collect::<BTreeSet<_>>();
        let (independent, dependent): (Vec<_>, Vec<_>) = self.members(&step.change.address).partition(|member| member.before.iter().all(|user| !ids.contains(user.as_str())));
        let mut failures = Vec::new();
        for members in <[_; 2]>::from((independent, dependent)) {
            let standing = self.standing();
            let removing = stream::iter(&members).map(|member| self.remove(step, runtime, member, &standing)).buffer_unordered(self.bound.get());
            failures.extend(removing.collect::<Vec<_>>().await.into_iter().filter_map(Result::err));
        }
        if let ([Segment::Machine(name), Segment::Release], []) = (step.change.address.segments(), failures.as_slice())
            && (self.plan.selection.is_whole() || self.inputs.former.contains(name))
        {
            let running = self.suppliers.state.released().filter_map(|(_, request)| Running::read(request).transpose()).collect::<Result<Vec<_>, _>>()?;
            let known = running.into_iter().filter_map(|mut held| held.images.remove(name)).collect::<Vec<_>>();
            discard_unneeded(&runtime.docker, self.suppliers.connections.project, &known, &[], true, self.bound).await?;
        }
        DeploymentError::all(failures)
    }

    fn standing(&self) -> BTreeSet<&str> {
        let settled = self.settled.lock();
        let left = self.plan.actions.iter().filter(|(target, _)| !matches!(settled.get(target), Some(Settlement::Removed | Settlement::Absent)));
        left.filter_map(|(target, _)| if let Target::Container { id, .. } = target { Some(id.as_str()) } else { None }).collect()
    }

    async fn remove(&self, step: &Step<'_, Address, DeploymentError>, runtime: &Runtime, member: &Member<'_>, standing: &BTreeSet<&str>) -> Result<(), DeploymentError> {
        let Member { target, effect, id, before } = *member;
        let removing = async {
            step.remaining()?;
            if !self.found.contains_key(target) && !runtime.holds(id) {
                return Ok(Settlement::Absent);
            }
            self.confirmed(target, effect)?;
            before.iter().all(|user| !standing.contains(user.as_str())).ok_or_else(|| RemovalError::refused("a container that uses it still stands"))?;
            let is_service = matches!(effect, Effect::Container { stage: Stage::Service | Stage::ServiceFrontend, .. });
            (!(self.is_blocked && is_service)).ok_or_else(in_use)?;
            match target {
                Target::Network { .. } => runtime.docker.remove_owned_network(self.suppliers.connections.project, id).await,
                _ => runtime.docker.remove_owned(self.suppliers.connections.project, id).await,
            }?;
            Ok::<_, DeploymentError>(Settlement::Removed)
        };
        let removed = removing.await;
        let settlement = removed.as_ref().map_or_else(Settlement::unavailable, Settlement::clone);
        self.settled.lock().insert(target.clone(), settlement);
        removed.map(drop).map_err(|error| error.during(format!("remove {target}")))
    }

    // --- [RESOURCES]

    async fn storage(&self, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let address = &step.change.address;
        let Effect::Storage { volumes, .. } = self.reviewed(address)? else { return Err(self.plan.stale(Difference::Observed).into()) };
        let claim = self.suppliers.claim;
        let state = claim.state();
        let removing = volumes.iter().map(async |(point, held)| {
            let Some(on) = &point.replica.machine else { return Ok(()) };
            let machine = machine_address(on, None);
            let runtime = self.runtime(&machine)?;
            let project = &self.inputs.operator.project;
            let backing = futures::future::OptionFuture::from(held.backing.as_ref().map(|backing| self.inputs.mount(&state, &runtime.docker, backing))).await.transpose()?;
            if let Some(volume) = runtime.docker.volume(&held.volume).await? {
                let directory = backing.as_ref().map(|(_, mount, name)| mount.path.join(name.as_ref()));
                let agrees = project.owns_volume(&volume, directory.as_deref()) && (held.backing.is_some() || held.loss(Some(&volume)).is_none());
                agrees.then_some(()).ok_or_else(|| self.plan.stale(Difference::Observed))?;
                claim.admit().await?;
                runtime.docker.remove_observed_volume(&volume).await?;
            }
            if let Some((remote, mount, name)) = backing {
                claim.admit().await?;
                mount.directory(&remote, Path::new(name.as_ref()), Directory::Remove).await?;
            }
            Ok::<_, DeploymentError>(())
        });
        DeploymentError::all(stream::iter(removing).buffer_unordered(self.bound.get()).collect::<Vec<_>>().await.into_iter().filter_map(Result::err))
    }

    async fn clear(&self, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let (state, address) = (self.suppliers.state, &step.change.address);
        let named = self.plan.actions.iter().filter_map(|(target, effect)| match target {
            Target::Resource(owner) if self.inputs.server(state, owner).is_some_and(|server| server.address == *address) => Some(self.confirmed(target, effect).map(|_| owner)),
            _ => None,
        });
        let named = named.collect::<Result<BTreeSet<_>, _>>()?;
        let Some(server) = named.first().and_then(|owner| self.inputs.server(state, owner)) else { return Ok(()) };
        let Cleared { settled, unnamed } = server.clear(&named, self.machines, self.is_blocked, self.bound).await?;
        settled.into_iter().for_each(|(owner, result)| step.settle_part(&owner, result));
        if !unnamed.is_empty() {
            let whole = server.whole();
            let reason = Reason::Stated(format!("it holds {}, which nobody named. Name `{whole}` to delete its volume with everything on it", unnamed.iter().format(", ")));
            self.settled.lock().insert(Target::Resource(whole), Settlement::Kept(reason));
        }
        Ok(())
    }

    async fn supply(&self, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let address = &step.change.address;
        let reviewed = self.reviewed(address)?;
        let is_standing = matches!(reviewed, Effect::Machine(found) if found.allocation.is_some());
        (!(self.is_blocked && is_standing)).ok_or_else(in_use)?;
        let state = self.suppliers.claim.state();
        if matches!(address.kind(), Kind::Tunnel | Kind::Zone) && dns::routed_resources(&state, |_| true)?.contains(address) {
            return Err(RemovalError::refused("a route still awaits DNS withdrawal").into());
        }
        if let Selection::Obsolete { data } = &self.plan.selection {
            let unnamed = self.inputs.unnamed(&state, address, data, self.bound).await?;
            unnamed.map_or(Ok(()), |reason| Err(RemovalError::refused(reason)))?;
        }
        if is_standing {
            self.expired(step).await?;
        }
        if matches!(reviewed, Effect::Machine(_)) {
            let request = self.inputs.named.retire_machines.iter().find(|request| Address::from(&request.machine) == *address).ok_or_else(|| self.plan.stale(Difference::Observed))?;
            let current = self.inputs.retirable(request, &state).await?;
            reviewed.is_confirmed(&Effect::Machine(current)).then_some(()).ok_or_else(|| self.plan.stale(Difference::Observed))?;
        }
        if matches!(address.kind(), Kind::Disk | Kind::Snapshot | Kind::Address | Kind::Image) {
            let current = self.inputs.look(&state, address).await?.map_err(|reason| RemovalError::refused(reason.to_string()))?;
            reviewed.is_confirmed(&Effect::Object(current)).then_some(()).ok_or_else(|| self.plan.stale(Difference::Observed))?;
        }
        Box::pin(self.suppliers.perform(step, None)).await
    }

    async fn order(&self, step: &mut Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let (target, state) = (&step.change.address, self.suppliers.state);
        let reviewed = self.reviewed(target)?;
        let (owner, id) = orders::key(target).ok_or_else(|| self.plan.stale(Difference::Observed))?;
        let request = orders::request(state, &owner, id).ok_or_else(|| self.plan.stale(Difference::Observed))?;
        self.inputs.order(state, target, &owner, request, Some((reviewed, step))).await.map(drop)
    }

    // --- [REPORTS]

    pub(super) fn report(self, outcomes: Vec<Outcome>, execution: Execution<Address, DeploymentError>, ended: Option<DeploymentError>) -> Applied {
        let (Execution { completed, failed, withheld }, mut settled) = (execution, self.settled.into_inner());
        let unsettled = |target: &Target, step: &Address| match (failed.get(step), withheld.get(step)) {
            (Some(failure), _) => Settlement::unavailable(failure),
            (None, Some(needs)) if needs.is_empty() => Settlement::Unavailable("the run ended before its turn".to_owned()),
            (None, Some(needs)) => Settlement::Unavailable(format!("waits for {}", needs.iter().format(", "))),
            (None, None) if matches!(self.found.get(target), Some(Effect::Abandoned(_))) => Settlement::Forgotten,
            (None, None) if completed.contains_key(step) => match self.found.get(target) {
                Some(Effect::Host(_)) => Settlement::Emptied,
                Some(Effect::Object(None) | Effect::Order { found: None, .. }) => Settlement::Absent,
                Some(Effect::Storage { volumes, .. }) if volumes.iter().all(|(point, _)| point.replica.machine.is_none()) => Settlement::Forgotten,
                Some(
                    Effect::Machine(ProviderImpact { allocation: Some(Allocation { removal: Removal::TermEnd, .. }), .. })
                    | Effect::Order { machine: Some(ProviderImpact { allocation: Some(Allocation { removal: Removal::TermEnd, .. }), .. }), .. },
                ) => Settlement::Kept(Reason::Stated("its renewal is off, so it runs until its paid term ends. Its record is gone".to_owned())),
                _ => Settlement::Removed,
            },
            (None, None) => Settlement::Absent,
        };
        let planned = self.plan.actions.iter().map(|(target, effect)| {
            let settlement = settled.remove(target).unwrap_or_else(|| unsettled(target, &changed(target, effect)));
            Outcome { target: target.clone(), settlement }
        });
        let planned = planned.collect::<Vec<_>>();
        let beside = settled.into_iter().map(|(target, settlement)| Outcome { target, settlement });
        Applied { outcomes: outcomes.into_iter().chain(planned).chain(beside).collect(), failures: crate::rollout::Outcome::unfinished(failed, BTreeMap::new(), ended).failures }
    }
}
