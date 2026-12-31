use core::marker::PhantomData;
use core::time::Duration;
use std::collections::BTreeSet;
use std::error::Report;

use bollard::models::{ContainerSummary, ContainerUpdateBody, RestartPolicy, RestartPolicyNameEnum};
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana_accounts::ObjectReference;
use zirbana_compute::fencing::{self, Ending, Halted};
use zirbana_compute::machines::Lifecycle;
use zirbana_docker::ProjectClient;
use zirbana_docker::containers::{State, names};
use zirbana_service_manager::{Control, ServiceId};
use zirbana_state::Holder;

use crate::DeploymentError;
use crate::accounts::providers::Account;
use crate::containers::volumes::shared;
use crate::host::ownership::{Component, ServiceRole};
use crate::machines::aliases::Aliases;
use crate::machines::daemons::{UnitName, service_prefix, services_on};
use crate::machines::servers::is_ordered;
use crate::operator::Claimed;
use crate::state::availability::{Availability, Confirmation, Evidence, Fenced};
use crate::state::work::steps::StepKind;
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[must_use]
#[derive(Debug)]
pub(crate) struct Fence<'claim> {
    pub(crate) evidence: Evidence,
    claim: PhantomData<&'claim Claim>,
}

#[derive(Debug, derive_more::Display)]
#[display("nothing proves that `{machine}` writes no more: {}", reasons.iter().format("; "))]
pub(crate) struct Unproven {
    machine: Name,
    reasons: NEVec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Restart {
    Kept,
    Withdrawn,
}

struct Target<'run> {
    claimed: Claimed<'run>,
    state: &'run Snapshot,
    machine: &'run Machine,
}

impl Target<'_> {
    const fn name(&self) -> &Name { self.machine.id.name() }

    // --- [WRITERS]

    async fn halt(&self, writers: &BTreeSet<Address>) -> Result<(), DeploymentError> {
        let Self { claimed, state, machine } = *self;
        let client = claimed.open(machine, state.into()).await?;
        let host = zirbana_machine::Machine::from(client.clone());
        let volumes = writers.iter().filter_map(|writer| state.volumes.at(writer)).collect::<Vec<_>>();
        let instances = writers.iter().filter_map(|writer| writer.root().try_as_instance_ref()).collect::<BTreeSet<_>>();
        shared::disconnect(&host, volumes.iter().filter_map(|volume| Some(volume.directory()?.1))).await?;
        let docker = claimed.claim.fenced(claimed.engine(&client)?);
        let services = services_on(host.clone()).await?;
        let units = instances.iter().map(|instance| UnitName::Member(instance.to_string()).service_name(&claimed.project)).collect::<BTreeSet<_>>();
        let installed = services.services(&service_prefix(&claimed.project)).await?.into_keys().filter(|id| units.contains(&id.name)).collect::<Vec<_>>();
        let ending = stream::iter(&installed).map(Ok).try_for_each(async |id: &ServiceId| {
            services.control_with(id, Control::Disable, async || Ok::<_, DeploymentError>(claimed.claim.admit().await?)).await?;
            services.stop(id).await?;
            Ok::<_, DeploymentError>(())
        });
        ending.await?;
        let restart = |_: &Snapshot, container: &ContainerSummary, component: &Component| {
            let is_member = matches!(component, Component::Service { instance, role: ServiceRole::Server } if instances.contains(instance));
            let mut mounted = container.mounts.iter().flatten().filter_map(|mount| mount.name.as_deref());
            is_member.then_some(Restart::Withdrawn).or_else(|| mounted.any(|name| volumes.iter().any(|volume| volume.name() == name)).then_some(Restart::Kept))
        };
        self.end(&docker, restart).await
    }

    async fn end(&self, docker: &ProjectClient, due: impl Fn(&Snapshot, &ContainerSummary, &Component) -> Option<Restart>) -> Result<(), DeploymentError> {
        let halting = async || {
            let listed = docker.summaries().await?;
            let state = self.claimed.claim.current().await?;
            let ending = listed.into_iter().filter_map(|container| {
                let restart = due(&state, &container, &Component::read(container.labels.as_ref())?)?;
                Some((container.id?, restart))
            });
            let halted = stream::iter(ending).map(async |(id, restart)| {
                let Some(container) = docker.container(&id).await? else { return Ok(true) };
                let policy = container.inspection.host_config.as_ref().and_then(|host| host.restart_policy.as_ref()?.name);
                let restarts = matches!(policy, Some(RestartPolicyNameEnum::ALWAYS | RestartPolicyNameEnum::UNLESS_STOPPED | RestartPolicyNameEnum::ON_FAILURE));
                if restarts && restart == Restart::Withdrawn {
                    let never = RestartPolicy { name: Some(RestartPolicyNameEnum::NO), ..RestartPolicy::default() };
                    docker.update(&id, ContainerUpdateBody { restart_policy: Some(never), ..ContainerUpdateBody::default() }).await?;
                }
                let is_down = matches!(container.state, State::Created | State::Refused(_) | State::Exited(_) | State::Dead(_));
                if !is_down {
                    docker.stop(&id).await?;
                }
                Ok::<_, DeploymentError>(!is_down)
            });
            halted.buffer_unordered(self.claimed.run.parallel.get()).try_fold(false, async |has_halted, is_halted| Ok(has_halted || is_halted)).await
        };
        while halting().await? {}
        Ok(())
    }

    // --- [POWER]

    async fn cut(&self, within: Duration, attested: Option<&Holder>) -> Result<Result<Evidence, String>, DeploymentError> {
        let attested = attested.map(|holder| Evidence::Attested { holder: holder.clone() });
        let Some(server) = self.state.server(&self.machine.id) else { return Ok(attested.ok_or_else(|| "no supplier is recorded that could switch it off".to_owned())) };
        let reading = async {
            let account = self.account(server).await?;
            let read = Halted::read(account.machines(), server).await?;
            Ok::<_, DeploymentError>((account, read))
        };
        let (account, running) = match (reading.await, attested) {
            (Err(failure), Some(attested)) => {
                tracing::warn!(machine = %self.machine.id, error = %failure, "its supplier does not say how its server is, so the word of its operator counts");
                return Ok(Ok(attested));
            }
            (read, _) => match read? {
                (_, Ok(halted)) => return Ok(Ok(halted.into())),
                (account, Err(running)) => (account, running),
            },
        };
        let local = self.state.volumes.owners_on(self.name());
        let ending = match running.observed.lifecycle {
            Lifecycle::Ephemeral if self.is_replaced() => Ending::Deletion,
            Lifecycle::Ephemeral =>
                return Ok(Err(format!(
                    "only its deletion ends server {}, as `zirbana machine replace {} {}` does{}",
                    server.identity.id,
                    self.claimed.name(),
                    self.machine.id,
                    if local.is_empty() { String::new() } else { format!(". That erases {}", local.iter().format(", ")) }
                ))),
            Lifecycle::Persistent { .. } | Lifecycle::Prepaid => Ending::Cut,
        };
        if let Some(objection) = self.objection(ending).await? {
            return Ok(Err(objection));
        }
        match fencing::fence(account.machines(), server, ending, Uuid::new_v4(), within).await {
            Ok(halted) => Ok(Ok(halted.into())),
            Err(refused) if refused.is_final() => Err(refused.into()),
            Err(unproven) => Ok(Err(Report::new(unproven).to_string())),
        }
    }

    async fn objection(&self, ending: Ending) -> Result<Option<String>, DeploymentError> {
        let Some(server) = self.state.server(&self.machine.id) else { return Ok(None) };
        let (id, local) = (&server.identity.id, self.state.volumes.owners_on(self.name()));
        if server.owner.is_none() {
            return Ok(Some(format!("server {id} belongs to somebody else, who alone may end it")));
        }
        let reading = (ending == Ending::Cut && !local.is_empty()).then(async || Ok::<_, DeploymentError>(self.account(server).await?.machines().recorded(server).await?));
        if OptionFuture::from(reading).await.transpose()?.flatten().is_some_and(|current| current.observed.lifecycle.loses_data_when_stopped()) {
            return Ok(Some(format!("switching server {id} off erases the disk with {}", local.iter().format(", "))));
        }
        let aliases = Aliases::read(&self.claimed, self.state).await?;
        Ok(aliases.exclusive(self.name(), self.state.capacity(self.machine), server).err().map(|error| error.to_string()))
    }

    fn is_replaced(&self) -> bool {
        let is_automatic = self.claimed.environment.recovery.automatic().is_some_and(|recovery| recovery.replace);
        is_automatic && is_ordered(self.machine) && self.state.volumes.local_to(self.name()).next().is_none()
    }

    async fn account(&self, server: &ObjectReference) -> Result<Account, DeploymentError> { Ok(self.claimed.accounts.compute(self.state.capacity(self.machine), Some(&server.identity.id)).await?) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'claim> Claimed<'claim> {
    pub(crate) async fn fence(&self, holding: &'claim Claim, machine: &Name, writers: &BTreeSet<Address>, within: Duration) -> Result<Result<Fence<'claim>, Unproven>, DeploymentError> {
        let state = self.claim.current().await?;
        let declared = self.declared_machine(machine, &state).ok_or_else(|| DeploymentError::unplanned(machine))?;
        let target = Target { claimed: *self, state: &state, machine: declared };
        let (availability, is_whole) = (state.target(declared).availability, writers.is_empty());
        let halted = if is_whole {
            Err("its server has to be off, as no single program is named".to_owned())
        } else {
            let halting = timeout(within, target.halt(writers)).await.map_err(|_| DeploymentError::refused(machine, format!("its writers did not end within {within:?}")));
            halting.flatten().map_err(|failure| failure.to_string())
        };
        let evidence = match (halted, availability) {
            (Ok(()), _) => Ok(Evidence::Halted),
            (Err(silence), down @ (Availability::Off { .. } | Availability::Lost { .. })) if down.is_lost() || !is_whole => {
                let attested = if let Availability::Lost { confirmation: Confirmation::Operator { holder, is_off: true }, .. } = &down { Some(holder) } else { None };
                match OptionFuture::from(shared_by(&state, writers).map(|filesystem| self.exclude(&state, machine, filesystem, within))).await {
                    Some(Ok(excluded)) => Ok(excluded),
                    excluded => {
                        let refused = excluded.and_then(Result::err).map(|failure| failure.to_string());
                        target.cut(within, attested).await?.map_err(|reason| NEVec::from((silence, refused.into_iter().chain([reason]).collect())))
                    }
                }
            }
            (Err(failure), _) => Err(nev![failure, "it is not recorded as lost".to_owned()]),
        };
        let fenced = match evidence {
            Ok(evidence) => Fenced { evidence, at: Timestamp::now() },
            Err(reasons) => return Ok(Err(Unproven { machine: machine.clone(), reasons })),
        };
        let recording = self.claim.update(|draft| {
            let condition = draft.conditions.entry(declared.id.clone()).or_default();
            let subjects = writers.iter().cloned().chain((is_whole || fenced.evidence.is_of_machine()).then(|| Address::from(&declared.id)));
            condition.fences.extend(subjects.into_iter().map(|subject| (subject, fenced.clone())));
        });
        recording.await?;
        holding.admit().await?;
        Ok(Ok(Fence { evidence: fenced.evidence, claim: PhantomData }))
    }

    pub(crate) async fn end_unrecorded(&self, machine: &Machine, within: Duration) -> Result<(), DeploymentError> {
        let (state, name) = (self.state(), machine.id.name());
        if state.work(&Address::from(StepKind::Runtime(name))).is_none() {
            return Ok(());
        }
        let (target, on) = (Target { claimed: *self, state: &state, machine }, ComputeTarget::from(machine.id.clone()));
        let unrecorded = |state: &Snapshot, container: &ContainerSummary, component: &Component| {
            let Component::Process { process, replica: Some(_) } = component else { return None };
            let mut here = state.replicas_of(Address::from(process)).members.iter().filter(|(_, member)| member.on == on);
            let is_unrecorded = !here.any(|(known, member)| names(container).any(|name| name == known) || container.id.is_some() && member.id == container.id);
            is_unrecorded.then_some(Restart::Withdrawn)
        };
        let ending = async {
            let client = self.open(machine, (&*state).into()).await?;
            target.end(&self.claim.fenced(self.engine(&client)?), unrecorded).await
        };
        timeout(within, ending).await.map_err(|_| DeploymentError::refused(name, format!("its former copies did not end within {within:?}")))?
    }

    pub(crate) async fn lift_fences(&self, machine: &Name, writers: &BTreeSet<Address>) -> Result<(), DeploymentError> {
        Ok(self.claim.update(|draft| draft.conditions.get_mut(machine).into_iter().for_each(|condition| condition.fences.retain(|writer, _| !writers.contains(writer)))).await?)
    }

    pub(crate) async fn objection(&self, machine: &Machine, ending: Ending) -> Result<Option<String>, DeploymentError> {
        Target { claimed: *self, state: &self.state(), machine }.objection(ending).await
    }
}

fn shared_by<'state>(state: &'state Snapshot, writers: &BTreeSet<Address>) -> Option<&'state Id<{ Kind::SharedFilesystem }>> {
    writers.iter().map(|writer| state.volumes.at(writer)?.shared_filesystem()).collect::<Option<BTreeSet<_>>>()?.into_iter().exactly_one().ok()
}
