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
use zirbana::environment::Environment;
use zirbana::machine::{Capacity, Machine};
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana_accounts::ObjectReference;
use zirbana_compute::fencing::{self, Ending, Halted};
use zirbana_compute::machines::Lifecycle;
use zirbana_docker::Docker;
use zirbana_docker::containers::{State, names};
use zirbana_service_manager::{Control, ServiceId};
use zirbana_state::Holder;

use crate::DeploymentError;
use crate::accounts::providers::Account;
use crate::changes::machine_address;
use crate::containers::volumes::shared;
use crate::errors::unsupported_by;
use crate::host::ownership::{Component, ServiceRole};
use crate::machines::aliases::Aliases;
use crate::machines::daemons::{manager, service_prefix};
use crate::machines::filesystems::exports;
use crate::machines::servers::is_ordered;
use crate::operator::Operator;
use crate::services::members;
use crate::state::availability::{Availability, Confirmation, Evidence, Fenced};
use crate::state::volumes::{NamedStorage, VolumeEntry};
use crate::state::work::Resource;
use crate::state::work::machines::MachineOrder;
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[must_use]
#[derive(Debug)]
pub(crate) struct Fence<'claim>(PhantomData<&'claim Claim>);

#[derive(Debug, thiserror::Error)]
pub(crate) enum FenceError {
    #[error("nothing proves that `{machine}` writes no more: {}", reasons.iter().format("; "))]
    Unproven { machine: Name, reasons: NEVec<String> },
    #[error(transparent)]
    Failed(#[from] DeploymentError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Restart {
    Kept,
    Withdrawn,
}

struct Target<'run> {
    operator: &'run Operator<'run>,
    environment: &'run Environment,
    claim: &'run Claim,
    state: &'run Snapshot,
    machine: &'run Machine,
}

impl Target<'_> {
    const fn name(&self) -> &Name { self.machine.id.name() }

    fn local(&self) -> BTreeSet<Address> { self.state.volumes.local_to(self.name()).map(VolumeEntry::owner).collect() }

    // --- [WRITERS]

    async fn halt(&self, writers: &BTreeSet<Address>) -> Result<(), DeploymentError> {
        let Self { operator, environment, claim, state, machine } = *self;
        let project = &operator.project;
        let client = operator.connections(environment).open(machine, state.into()).await?;
        let host = zirbana_machine::Machine::from(client.clone());
        let volumes = writers.iter().filter_map(|writer| state.volumes.named_at(writer)).map(VolumeEntry::from);
        let (linked, own): (Vec<_>, Vec<_>) = volumes.partition(|volume| volume.shared_filesystem().is_some());
        let programs = writers.iter().filter(|writer| !matches!(writer.root(), Segment::Volume(_))).collect::<BTreeSet<_>>();
        if programs.is_empty() && linked.is_empty() && own.is_empty() {
            return Ok(());
        }
        shared::disconnect(&host, linked.iter().filter_map(|volume| Some(volume.directory()?.1))).await?;
        let docker = claim.fenced(operator.engine(&client)?);
        let services = manager(host.clone(), &host.home().await?);
        let prefix = service_prefix(project);
        let units = programs.iter().copied().filter_map(unit).map(|unit| format!("{prefix}{unit}")).collect::<BTreeSet<_>>();
        let installed = services.observe(&prefix, &[]).await?.services.into_keys().filter(|id| units.contains(&id.name)).collect::<Vec<_>>();
        let ending = stream::iter(&installed).map(Ok).try_for_each(async |id: &ServiceId| {
            services.control_with(id, Control::Disable, async || Ok::<_, DeploymentError>(claim.admit().await?)).await?;
            services.stop(id).await?;
            Ok::<_, DeploymentError>(())
        });
        ending.await?;
        let mounts = |container: &ContainerSummary, volumes: &[VolumeEntry<'_>]| {
            let mut names = container.mounts.iter().flatten().filter_map(|mount| mount.name.as_deref());
            names.any(|name| volumes.iter().any(|volume| volume.name() == name))
        };
        let restart = |_: &Snapshot, container: &ContainerSummary, component: &Component| {
            let is_writer = mounts(container, &own) || programs.iter().any(|writer| runs(writer, component));
            is_writer.then_some(Restart::Withdrawn).or_else(|| mounts(container, &linked).then_some(Restart::Kept))
        };
        self.end(&docker, restart).await
    }

    async fn end(&self, docker: &Docker, due: impl Fn(&Snapshot, &ContainerSummary, &Component) -> Option<Restart>) -> Result<(), DeploymentError> {
        let halting = async || {
            let listed = docker.project_containers(&self.operator.project).await?;
            let state = self.claim.current().await?;
            let ending = listed.into_iter().filter_map(|container| {
                let restart = due(&state, &container, &Component::read(container.labels.as_ref())?)?;
                Some((container.id?, restart))
            });
            let halted = stream::iter(ending).map(async |(id, restart)| {
                let Some(container) = docker.container(&id).await? else { return Ok(false) };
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
            halted.buffer_unordered(self.operator.parallel.get()).try_fold(false, async |has_halted, is_halted| Ok(has_halted || is_halted)).await
        };
        halting().await?;
        while halting().await? {}
        Ok(())
    }

    // --- [POWER]

    async fn cut(&self, within: Duration, attested: Option<&Holder>) -> Result<Option<Result<Evidence, String>>, DeploymentError> {
        let attested = attested.map(|holder| Ok(Evidence::Attested { holder: holder.clone() }));
        let Some(server) = self.server() else { return Ok(attested) };
        let reading = async {
            let account = self.account(server).await?;
            let halted = Halted::read(account.machines(), server).await?;
            Ok::<_, DeploymentError>((account, halted))
        };
        let (account, halted) = match (reading.await, attested) {
            (Err(failure), Some(attested)) => {
                tracing::warn!(machine = %self.machine.id, error = %Report::new(failure), "its supplier does not say how its server is, so the word of its operator counts");
                return Ok(Some(attested));
            }
            (read, _) => read?,
        };
        if let Some(halted) = halted {
            return Ok(Some(Ok(proof(&halted))));
        }
        let (machines, local) = (account.machines(), self.local());
        let ending = match machines.recorded(server).await?.map(|current| current.observed.lifecycle) {
            Some(Lifecycle::Ephemeral) if self.is_replaced() => Ending::Deletion,
            Some(Lifecycle::Ephemeral) =>
                return Ok(Some(Err(format!(
                    "only its deletion ends server {}, as `zirbana machine replace {} {}` does{}",
                    server.identity.id,
                    self.environment.id.name(),
                    self.machine.id,
                    if local.is_empty() { String::new() } else { format!(". That erases {}", local.iter().format(", ")) }
                )))),
            Some(Lifecycle::Persistent { .. } | Lifecycle::Prepaid) | None => Ending::Cut,
        };
        if let Some(objection) = self.objection(ending).await? {
            return Ok(Some(Err(objection)));
        }
        match fencing::fence(machines, server, ending, Uuid::new_v4(), within).await {
            Ok(halted) => Ok(Some(Ok(proof(&halted)))),
            Err(fencing::FenceError::Unproven(source)) => Ok(Some(Err(Report::new(source).to_string()))),
            Err(fencing::FenceError::Failed(source)) => Err(source.into()),
        }
    }

    async fn objection(&self, ending: Ending) -> Result<Option<String>, DeploymentError> {
        let Self { operator, environment, state, machine, .. } = *self;
        let Some(server) = self.server() else { return Ok(None) };
        let id = &server.identity.id;
        if server.owner.is_none() {
            return Ok(Some(format!("server {id} belongs to somebody else, who alone may end it")));
        }
        let local = self.local();
        let erases = match ending {
            Ending::Cut if !local.is_empty() => self.account(server).await?.machines().recorded(server).await?.is_some_and(|current| current.observed.lifecycle.loses_data_when_stopped()),
            Ending::Cut | Ending::Deletion => false,
        };
        if erases {
            return Ok(Some(format!("switching server {id} off erases the disk with {}", local.iter().format(", "))));
        }
        let aliases = Aliases::read(&operator.connections(environment), state).await?;
        Ok(aliases.exclusive(machine.id.name(), self.capacity(), server).err().map(|error| Report::new(error).to_string()))
    }

    fn server(&self) -> Option<&ObjectReference> { self.state.outputs::<MachineOrder>(&Address::from(&self.machine.id)).map(|order| &order.object) }

    fn capacity(&self) -> &Capacity { self.state.work(&Address::from(&self.machine.id)).and_then(MachineOrder::work).map_or(&self.machine.capacity, |order| &order.capacity) }

    fn is_replaced(&self) -> bool {
        let is_automatic = self.environment.recovery.automatic().is_some_and(|recovery| recovery.replace);
        is_automatic && is_ordered(self.machine) && self.state.volumes.local_to(self.name()).next().is_none()
    }

    async fn account(&self, server: &ObjectReference) -> Result<Account, DeploymentError> {
        Ok(self.operator.connections(self.environment).accounts(self.machine).await?.compute(self.capacity(), Some(&server.identity.id)).await?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn fence<'claim>(
    operator: &Operator<'_>,
    claim: &'claim Claim,
    holding: &'claim Claim,
    machine: &Name,
    writers: &BTreeSet<Address>,
    within: Duration,
) -> Result<Fence<'claim>, FenceError> {
    let state = claim.current().await.map_err(DeploymentError::from)?;
    let unknown = || DeploymentError::Unplanned { name: machine.clone() };
    let environment = operator.environment.ok_or_else(unknown)?;
    let declared = environment.machines.iter().chain(state.declared.iter().flat_map(|applied| &applied.machines)).find(|declared| declared.id.name() == machine).ok_or_else(unknown)?;
    let target = Target { operator, environment, claim, state: &state, machine: declared };
    let unproven = |reasons| FenceError::Unproven { machine: machine.clone(), reasons };
    let availability = state.availability(declared);
    let is_whole = writers.is_empty() && matches!(availability, Availability::Lost { .. });
    let (located, astray): (BTreeSet<_>, Vec<_>) = writers.iter().map(|writer| located(writer, machine).ok_or_else(|| format!("{writer} names no program there"))).partition_result();
    let unclaimed = writers.iter().filter(|writer| !holding.writes(&writer.operation())).map(|writer| format!("another holder may start {writer} again"));
    let unnamed = (writers.is_empty() && !is_whole).then(|| "no writer is named, and it is not recorded as lost".to_owned());
    NEVec::try_from_vec(astray.into_iter().chain(unclaimed).chain(unnamed).collect()).map_or(Ok(()), |reasons| Err(unproven(reasons)))?;
    let halted = if is_whole {
        Err("its server has to be off, as no single program is named".to_owned())
    } else {
        let halting = timeout(within, target.halt(&located)).await.map_err(|_| unsupported_by(machine, format!("its writers did not end within {within:?}")));
        halting.flatten().map_err(|failure| Report::new(failure).to_string())
    };
    let evidence = match (halted, availability) {
        (Ok(()), _) => Evidence::Halted,
        (Err(silence), down @ (Availability::Off { .. } | Availability::Lost { .. })) => {
            let attested = if let Availability::Lost { confirmation: Confirmation::Operator { holder, is_off: true }, .. } = &down { Some(holder) } else { None };
            match OptionFuture::from(shared_by(&state, writers).map(|filesystem| exports::exclude(operator, &state, machine, filesystem, within))).await {
                Some(Ok(excluded)) => excluded,
                excluded => {
                    let answer = target.cut(within, attested).await?.unwrap_or_else(|| Err("no supplier is recorded that could switch it off".to_owned()));
                    let refused = excluded.and_then(Result::err).map(|failure| Report::new(failure).to_string());
                    answer.map_err(|reason| unproven(NEVec::from((silence, refused.into_iter().chain([reason]).collect()))))?
                }
            }
        }
        (Err(failure), Availability::Absent | Availability::Ordered { .. } | Availability::Active | Availability::Cordoned { .. }) =>
            return Err(unproven(nev![failure, "it is not recorded as lost".to_owned()])),
    };
    let fenced = Fenced { evidence, at: Timestamp::now() };
    let recording = claim.update(|draft| {
        let condition = draft.conditions.entry(declared.id.clone()).or_default();
        let is_machine_down = !matches!(fenced.evidence, Evidence::Halted | Evidence::Excluded { .. });
        let subjects = writers.iter().cloned().chain((is_whole || is_machine_down).then(|| Address::from(&declared.id)));
        condition.fences.extend(subjects.into_iter().map(|subject| (subject, fenced.clone())));
        Ok::<_, DeploymentError>(())
    });
    recording.await?;
    holding.admit().await.map_err(DeploymentError::from)?;
    Ok(Fence(PhantomData))
}

pub(crate) async fn end_unrecorded(operator: &Operator<'_>, claim: &Claim, machine: &Machine, within: Duration) -> Result<(), DeploymentError> {
    let (state, name) = (claim.state(), machine.id.name());
    let environment = operator.environment.ok_or_else(|| DeploymentError::Unplanned { name: name.clone() })?;
    if state.work(&machine_address(name, Some(Segment::Runtime))).is_none() {
        return Ok(());
    }
    let (target, on) = (Target { operator, environment, claim, state: &state, machine }, ComputeTarget::from(machine.id.clone()));
    let unrecorded = |state: &Snapshot, container: &ContainerSummary, component: &Component| {
        let Component::Process { process, replica: Some(_) } = component else { return None };
        let is_unrecorded = state.lacks_copy(process, &on, |known, member| names(container).any(|name| name == known) || container.id.is_some() && member.id == container.id);
        is_unrecorded.then_some(Restart::Withdrawn)
    };
    let ending = async {
        let client = operator.connections(environment).open(machine, (&*state).into()).await?;
        target.end(&claim.fenced(operator.engine(&client)?), unrecorded).await
    };
    timeout(within, ending).await.map_err(|_| unsupported_by(name, format!("its former copies did not end within {within:?}")))?
}

pub(crate) async fn lift(claim: &Claim, machine: &Name, writers: &BTreeSet<Address>) -> Result<(), DeploymentError> {
    let lifting = claim.update(|draft| {
        draft.conditions.get_mut(machine).into_iter().for_each(|condition| condition.fences.retain(|writer, _| !writers.contains(writer)));
        Ok(())
    });
    lifting.await
}

pub(crate) async fn objection(operator: &Operator<'_>, environment: &Environment, claim: &Claim, machine: &Machine, ending: Ending) -> Result<Option<String>, DeploymentError> {
    Target { operator, environment, claim, state: &claim.state(), machine }.objection(ending).await
}

fn located(writer: &Address, machine: &Name) -> Option<Address> {
    let is_elsewhere = writer.segments().iter().any(|segment| matches!(segment, Segment::Machine(on) if on != machine));
    let mut segments = writer.segments().iter().filter(|segment| !matches!(segment, Segment::Machine(_))).cloned();
    let root = segments.next().filter(|root| !is_elsewhere && matches!(root, Segment::App(_) | Segment::Container(_) | Segment::Daemon(_) | Segment::Instance(_) | Segment::Volume(_)))?;
    Some(segments.fold(root.into(), |address: Address, segment| address.child(segment)))
}

fn shared_by<'state>(state: &'state Snapshot, writers: &BTreeSet<Address>) -> Option<&'state Id<{ Kind::SharedFilesystem }>> {
    let filesystems = writers.iter().map(|writer| match &state.volumes.named_at(writer)?.1.storage {
        NamedStorage::Shared { filesystem, .. } => Some(filesystem),
        NamedStorage::Machine { .. } | NamedStorage::Cluster { .. } | NamedStorage::Disk { .. } => None,
    });
    filesystems.collect::<Option<BTreeSet<_>>>()?.into_iter().exactly_one().ok()
}

fn unit(writer: &Address) -> Option<String> {
    match writer.segments() {
        [Segment::Daemon(name)] => Some(name.to_string()),
        [Segment::Instance(instance), ..] => Some(members::unit(instance)),
        _ => None,
    }
}

fn runs(writer: &Address, component: &Component) -> bool {
    match (writer.segments(), component) {
        ([Segment::Instance(written), ..], Component::Service { instance, role: ServiceRole::Server }) => written == instance,
        _ => writer.contains(&component.into()),
    }
}

fn proof(halted: &Halted) -> Evidence {
    let server = halted.server().id.clone();
    match halted.evidence() {
        fencing::Evidence::Off => Evidence::Off { server },
        fencing::Evidence::Suspended => Evidence::Suspended { server },
        fencing::Evidence::Deleted | fencing::Evidence::Absent => Evidence::Gone { server },
    }
}
