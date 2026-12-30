use core::net::SocketAddr;
use core::num::NonZero;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use serde::Serialize;
use serde_with::{DisplayFromStr, serde_as};
use tokio::time::Instant;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::machine::assets::Asset;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Producer, Segment};
use zirbana_code_hosts::Commit;
use zirbana_provisioning::execution;
use zirbana_provisioning::graph::{Wait, waiting};
use zirbana_state::records::Fingerprint;
use zirbana_state::{Scope, StateFailure};

use self::rollouts::{OpenRollout, Paused};
use self::standing::{Selection, Standing};
use crate::DeploymentError;
use crate::application::copies::{self, Converged, Waiting};
use crate::application::runtime::{Launch, Platform};
use crate::definition::target::Apps;
use crate::errors::{ErrorReport, refused};
use crate::host::{Host, Run, boxed};
use crate::machines::configuration::unopened;
use crate::network::ingress;
use crate::operator::Operator;
use crate::plan::notes::Note;
use crate::plan::report::Plan;
use crate::plan::{Cut, Intended, Proposal, Review};
use crate::state::availability::{Availability, Cause, Vacancy};
use crate::state::replicas::{Member, Replicas, Service};
use crate::state::volumes::VolumeEntry;
use crate::state::work::Work;
use crate::state::work::filesystems::{DiskExport, FilesystemMount, Unexport, Unmount};
use crate::state::work::storage::{Attachment, Filesystem};
use crate::state::{Claim, DeploymentIdentity, Snapshot, claimed, environment_address};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod addresses;
pub(crate) mod apply;
mod candidates;
pub mod delivery;
pub mod machines;
pub mod promotion;
mod retention;
pub mod rollback;
pub mod rollouts;
pub mod runs;
pub(crate) mod standing;
pub(crate) mod steps;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Applied {
    pub plan: Plan,
    #[serde(flatten)]
    pub outcome: Outcome,
}

#[serde_as]
#[derive(Debug, Default, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub release: Option<DeploymentIdentity>,
    pub released: BTreeSet<Name>,
    pub removed: BTreeSet<Name>,
    pub machines: BTreeMap<Name, MachineApplied>,
    pub notes: Vec<Note>,
    #[serde_as(serialize_as = "BTreeMap<DisplayFromStr, _>")]
    pub unfinished: BTreeMap<Address, Unfinished>,
    #[serde_as(serialize_as = "Vec<ErrorReport>")]
    #[schemars(with = "Vec<String>")]
    pub failures: Vec<DeploymentError>,
}

impl Outcome {
    pub(crate) fn of(unfinished: BTreeMap<Address, execution::Unfinished<Address, DeploymentError>>, ended: Option<DeploymentError>) -> Self {
        Self { unfinished: unfinished.into_iter().map(|(address, unfinished)| (address, unfinished.into())).collect(), failures: ended.into_iter().collect(), ..Self::default() }
    }

    #[must_use]
    pub const fn is_complete(&self) -> bool { self.unfinished.is_empty() && self.failures.is_empty() }

    pub fn withheld(&self) -> impl Iterator<Item = (&Address, &BTreeMap<Producer, Wait>)> {
        self.unfinished.iter().filter_map(|(address, unfinished)| match unfinished {
            Unfinished::Withheld(needs) => Some((address, needs)),
            Unfinished::Pending(_) | Unfinished::Failed(_) | Unfinished::Rolling(_) => None,
        })
    }

    pub fn rolling(&self) -> impl Iterator<Item = (&Address, &OpenRollout)> {
        self.unfinished.iter().filter_map(|(address, unfinished)| if let Unfinished::Rolling(rollout) = unfinished { Some((address, &**rollout)) } else { None })
    }

    pub fn errors(&self) -> impl Iterator<Item = &DeploymentError> {
        let unfinished = self.unfinished.values().filter_map(|unfinished| match unfinished {
            Unfinished::Pending(error) | Unfinished::Failed(error) => Some(error),
            Unfinished::Withheld(_) | Unfinished::Rolling(_) => None,
        });
        unfinished.chain(&self.failures)
    }

    pub fn into_errors(self) -> impl Iterator<Item = DeploymentError> {
        let unfinished = self.unfinished.into_iter().filter_map(|(address, unfinished)| match unfinished {
            Unfinished::Pending(error) | Unfinished::Failed(error) => Some(error.at(address)),
            Unfinished::Rolling(rollout) => rollout.is_paused().then(|| DeploymentError::from(Paused(*rollout)).at(address)),
            Unfinished::Withheld(_) => None,
        });
        unfinished.chain(self.failures)
    }
}

#[serde_as]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Unfinished {
    Pending(
        #[serde_as(as = "ErrorReport")]
        #[schemars(with = "String")]
        DeploymentError,
    ),
    Failed(
        #[serde_as(as = "ErrorReport")]
        #[schemars(with = "String")]
        DeploymentError,
    ),
    Withheld(BTreeMap<Producer, Wait>),
    Rolling(Box<OpenRollout>),
}

impl From<execution::Unfinished<Address, DeploymentError>> for Unfinished {
    fn from(unfinished: execution::Unfinished<Address, DeploymentError>) -> Self {
        match unfinished {
            execution::Unfinished::Pending(error) => Self::Pending(error),
            execution::Unfinished::Failed(error) => Self::Failed(error),
            execution::Unfinished::Withheld(needs) => Self::Withheld(needs.into_iter().map(|(needed, wait)| (needed.into(), wait)).collect()),
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MachineApplied {
    pub host: String,
    pub services: Vec<PublishedService>,
    pub processes: Vec<Launch>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PublishedService {
    pub instance: Name,
    pub port: NonZero<u16>,
    pub endpoint: SocketAddr,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Promotion {
    pub source: Option<Commit>,
    pub restores: Option<Uuid>,
    pub expected: Option<Fingerprint> = None,
    pub publication: Option<Uuid> = None,
}

impl Promotion {
    pub(crate) const fn delivers(&self) -> bool { self.source.is_some() && self.restores.is_none() }
}

impl fmt::Display for Applied {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { plan, outcome: outcome @ Outcome { released, removed, machines, notes, .. } } = self;
        write!(out, "{plan}")?;
        for (machine, applied) in machines {
            for PublishedService { instance, port, endpoint } in &applied.services {
                writeln!(out, "{machine} {instance} port {port} at {endpoint} on {}", applied.host)?;
            }
            for process in &applied.processes {
                match process.endpoint {
                    Some(_) => writeln!(out, "{machine} {process} on {}", applied.host)?,
                    None => writeln!(out, "{machine} {process}")?,
                }
            }
        }
        released.iter().try_for_each(|app| writeln!(out, "app {app} released"))?;
        removed.iter().try_for_each(|app| writeln!(out, "app {app} removed"))?;
        notes.iter().filter(|note| !plan.notes().contains(note)).try_for_each(|note| writeln!(out, "note: {note}"))?;
        outcome.rolling().try_for_each(|(address, rollout)| writeln!(out, "{address}: {rollout}"))?;
        outcome.withheld().filter(|(address, _)| !plan.awaiting_restore.contains_key(*address)).try_for_each(|(address, needs)| match needs.first_key_value() {
            Some(_) => writeln!(out, "{address} {}", waiting(needs)),
            None => writeln!(out, "{address} is pending, as the run ended first"),
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn apply(run: &Run, document: &Document, (environment, apps): (&Name, &Apps), host: &Host) -> Result<Applied, DeploymentError> {
    let mut outdated = None;
    loop {
        let intended = boxed(|| Intended::read(run, document, environment, host)).await?;
        let proposal = boxed(|| Proposal::prepare(run, &intended, apps, host)).await?;
        let failure = match boxed(|| proposal.apply(run)).await {
            Err(failure @ (DeploymentError::Store(StateFailure::Changed { .. }) | DeploymentError::Stale { .. })) => failure,
            applied => break applied,
        };
        let operator = Operator::connecting(run, document, Some(crate::definition::target::environment(document, environment)?), host);
        let lease = run.bounded(async || Ok::<_, DeploymentError>(operator.store().await?.environment(environment).lease)).await?;
        if outdated.get_or_insert_with(Instant::now).elapsed() >= lease {
            break Err(failure);
        }
        tracing::info!(%environment, reason = %failure, "plans again, as nothing of the outdated plan has begun");
    }
}

pub(crate) async fn converge_machine(run: &Run, operator: &Operator<'_>, claim: &Claim, machine: &Machine) -> Result<Outcome, DeploymentError> {
    let (state, named) = (claim.state(), operator.environment.ok_or_else(|| refused(&Address::from(&machine.id), "belongs to no named environment"))?);
    let retains = match state.availability(machine) {
        Availability::Absent | Availability::Off { .. } | Availability::Lost { .. } => return Ok(Outcome::default()),
        Availability::Ordered { .. } => false,
        Availability::Active | Availability::Cordoned { .. } => true,
    };
    let (environment, running) = (named.id.name(), state.running());
    let restored = (!running.is_empty()).then(|| rollback::declared(operator.document, environment, &state, &running, None)).transpose()?;
    let (mut document, contents) = restored.unwrap_or_else(|| (operator.document.clone(), BTreeMap::new()));
    let restored = document.environments.iter_mut().find(|declared| declared.id == named.id).ok_or_else(|| rollback::RestoreError::Changed(environment.clone()))?;
    rollback::pin_containers(&state, restored)?;
    let waiting = crate::continuity::replacement::waiting(operator, &state)?;
    let declared = crate::definition::target::placement(&document, crate::definition::target::environment(&document, environment)?, &state.native())?.dependencies;
    let awaited = state.condition(machine.id.name()).into_iter().flat_map(|condition| &condition.awaiting).filter_map(|(data, archive)| Some((data.instance()?, &archive.owners)));
    let restoring = awaited.flat_map(|(instance, owners)| owners.iter().cloned().chain([state.services.address(instance)])).filter(|part| declared.declares(part));
    let workloads = standing(&state, &machine.id).filter(|workload| retains && declared.declares(workload) && !waiting.contains(workload)).chain(restoring).collect();
    let proposal =
        Box::pin(Proposal::restoring(run, &document, environment, operator.host, &contents, &Apps::new(), Review::Machine(Cut { machine: &machine.id, workloads: &workloads, scope: claim.scope() })))
            .await?;
    let outcome = Box::pin(proposal.apply_claimed(run, claim)).await?.outcome;
    let unfetched = Box::pin(candidates::fetch(run, operator, claim, machine)).await?.into_iter().map(|(artifacts, error)| (artifacts, Unfinished::Failed(error)));
    Ok(Outcome { unfinished: outcome.unfinished.into_iter().chain(unfetched).collect(), ..outcome })
}

pub(crate) async fn converge(run: &Run, operator: &Operator<'_>, machine: &Machine) -> Result<Vacancy, DeploymentError> {
    let (on, state) = (ComputeTarget::from(machine.id.clone()), run.bounded(async || operator.state().await).await?);
    let is_returning = matches!(state.availability(machine), Availability::Cordoned { cause: Cause::Return, .. });
    let is_incomplete = !state.incomplete().is_empty();
    let takes_work_again = state.takes_work_again(&machine.id);
    let (is_arriving, is_lost) = (is_returning || takes_work_again, state.is_lost(machine.id.name()));
    if !is_incomplete && !state.replicas.values().any(|replicas| takes_work_again || is_returning || replicas.stands_on(&on)) {
        return Ok(Vacancy::Ready);
    }
    let converging = Standing::during(run, operator, &state, Selection::Machine(machine), async |operator, standing| {
        let unended = OptionFuture::from(is_returning.then(|| standing.end_unrecorded(&state, &on))).await.transpose()?.flatten();
        if let Some(waiting) = unended {
            return Ok((vec![format!("{on} {waiting}")], BTreeMap::new(), None));
        }
        let Standing { processes, moves, unmet, .. } = standing;
        let connectivity = standing.connectivity(&state);
        let addresses = connectivity.current_addresses(state.replicas.values().flat_map(|replicas| replicas.members.values()), |machine| standing.running(&machine.clone().into()).is_some());
        let has_moved = |replicas: &Replicas| replicas.members.values().any(|member| addresses.differ_for(member));
        let is_shut_out = |(process, replicas): &(&Address, &Replicas)| is_arriving && (has_moved(replicas) || !unopened(&connectivity, process).is_empty());
        let shut_out = state.replicas.iter().filter(is_shut_out).filter_map(|(process, _)| ProcessReference::try_from(process).ok());
        let processes = &processes.iter().cloned().chain(shut_out).collect::<BTreeSet<_>>();
        if let Some(claimed) = OptionFuture::from((!moves.is_empty()).then(|| copies::place(run, operator, moves))).await.transpose()?.flatten() {
            return Ok((vec![claimed.to_string()], BTreeMap::new(), None));
        }
        let Converged { waiting, failed, .. } = copies::converge(run, operator, standing, processes).await?;
        let Converged { failed: unreaped, .. } = copies::reap(run, operator, standing, processes).await?;
        let is_named = operator.environment.is_some_and(|environment| !environment.clusters.is_empty());
        let incomplete = if is_incomplete || is_named { Box::pin(ingress::complete(run, operator, None, &connectivity, |_| true)).await.err() } else { None };
        let mut clusters = operator.environment.into_iter().flat_map(|environment| &environment.clusters).filter(|_| is_arriving);
        let joined = clusters.find(|cluster| cluster.members().any(|member| *member == machine.id));
        let renewed = OptionFuture::from(joined.map(|cluster| Box::pin(ingress::republish(run, operator, &connectivity, &cluster.id)))).await.and_then(Result::err);
        let resolves = |waiting: &Waiting| match waiting {
            Waiting::Claimed(_) | Waiting::Starting { .. } | Waiting::Former { source: None, .. } | Waiting::Running(_) | Waiting::Silent(_) => true,
            Waiting::Unavailable { .. } | Waiting::Former { source: Some(_), .. } => !is_arriving,
            Waiting::Unprepared { .. } => is_lost,
            Waiting::Short { .. } | Waiting::Outdated { .. } => false,
        };
        let waiting = waiting.iter().filter(|(_, waiting)| resolves(waiting)).map(|(process, waiting)| format!("{process} {waiting}"));
        let unplaced = unmet.iter().filter(|_| is_lost).map(|(process, short)| {
            let limits = short.limits.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ");
            format!("{process} has a place for {} of {} copies: {limits}", short.placed, short.desired)
        });
        Ok((waiting.chain(unplaced).collect(), failed.into_iter().chain(unreaped).collect(), incomplete.or(renewed)))
    });
    let (waiting, failed, incomplete) = Box::pin(converging).await?;
    match rollouts::failures(failed) {
        Err(failure) if is_arriving => tracing::warn!(machine = %machine.id, error = %Report::new(failure), "copies do not start on a machine that takes work again"),
        failed => failed?,
    }
    let state = run.bounded(async || operator.state().await).await?;
    let is_awaited = state.is_open_to_visitors(&machine.id) && !state.lacking(&machine.id).is_empty();
    let unrouted = incomplete.map(|error| Report::new(error).to_string());
    unrouted.iter().filter(|_| !is_awaited).for_each(|error| tracing::warn!(machine = %machine.id, %error, "another entrance does not carry every route yet"));
    let staying = state.replicas.iter().filter(|_| state.availability(machine).retains_work() && !is_returning).filter_map(|(process, replicas)| {
        let stays = |member: &Member| match member.service {
            Service::Leaving { until } => Some(format!("a copy of {process} drains until {until}")),
            Service::Serving if !replicas.places.contains_key(&on) => Some(format!("a copy of {process} still serves there")),
            Service::Starting { .. } | Service::Serving | Service::Stopped => None,
        };
        replicas.members.values().filter(|member| member.on == on).find_map(stays)
    });
    Ok(waiting.into_iter().chain(unrouted.filter(|_| is_awaited)).chain(staying).map(|reason| Vacancy::Waiting { reason }).collect())
}

pub(crate) fn claimed_by(state: &Snapshot, named: &Environment, machine: &Id<{ Kind::Machine }>) -> Scope {
    let is_attached = |work: &Work| match work {
        Work::Attachment(Attachment { machine: on, .. })
        | Work::Filesystem(Filesystem { on, .. })
        | Work::Export(DiskExport { on, .. })
        | Work::Unexport(Unexport { from: on, .. })
        | Work::Mount(FilesystemMount { on, .. })
        | Work::Unmount(Unmount { on }) => on == machine,
        _ => false,
    };
    let recorded = state.records.iter().filter(|(address, record)| matches!(address.segments(), [Segment::Mesh(_)]) || record.current.as_ref().is_some_and(|request| is_attached(&request.work)));
    let attached = named.assets().filter(|asset| asset.attachment() == Some(machine)).map(Asset::address);
    let instances = state.stored().filter(|(_, home)| *home == machine.name()).map(|(instance, _)| state.services.address(instance));
    let volumes = state.volumes.stored_on(machine.name()).map(VolumeEntry::owner);
    let held = recorded.map(|(address, _)| claimed(address)).chain(attached).chain(instances).chain(volumes);
    Scope::write(iter::once(Address::from(machine)).chain(held).chain(standing(state, machine))).reading([environment_address(), Segment::Artifacts.into()])
}

pub(crate) fn standing<'state>(state: &'state Snapshot, machine: &'state Id<{ Kind::Machine }>) -> impl Iterator<Item = Address> + 'state {
    let stands_here = move |work: &Work| match work {
        Work::Container(container) => container.on.as_ref().and_then(ComputeTarget::try_as_machine_ref) == Some(machine),
        Work::Daemon(daemon) => daemon.on.as_ref() == Some(machine),
        Work::Server(server) => server.on.contains(machine),
        _ => false,
    };
    let recorded = state.records.iter().filter(move |(_, record)| record.current.as_ref().is_some_and(|request| stands_here(&request.work)));
    recorded.map(|(address, _)| match address.segments() {
        [instance @ Segment::Instance(_), Segment::Runtime] => instance.clone().into(),
        _ => address.clone(),
    })
}

pub(crate) async fn recover(run: &Run, document: &Document, environment: &Name, host: &Host, claim: &Claim, owners: &BTreeSet<Address>) -> Result<Option<Applied>, DeploymentError> {
    let (named, state) = (crate::definition::target::environment(document, environment)?, claim.state());
    let intent = crate::definition::target::placement(document, named, &state.native())?;
    let waiting = crate::continuity::replacement::writers(&state, &intent.dependencies);
    let rolling = state.rolling_apps().map(|app| Address::from(&app)).collect::<BTreeSet<_>>();
    let is_released = |owner: &Address| owner.kind() != Kind::App || !rolling.contains(owner) && state.work(&owner.child(Segment::Release)).is_some();
    let owners = owners
        .iter()
        .filter(|owner| !waiting.contains_key(*owner) && is_released(owner))
        .filter(|owner| match owner.segments() {
            [Segment::Machine(machine), Segment::Daemons] => named.machines.iter().any(|on| on.id.name() == machine),
            _ => intent.dependencies.declares(owner),
        })
        .cloned()
        .collect::<BTreeSet<_>>();
    if owners.is_empty() {
        return Ok(None);
    }
    let apps = owners.iter().filter_map(|owner| Id::try_from(owner).ok()).collect::<Apps>();
    let (document, images) = rollback::recovery(document, named, &state, &apps)?;
    let proposal = Box::pin(Proposal::restoring(run, &document, environment, host, &images, &apps, Review::Recovery(&owners))).await?;
    Box::pin(proposal.apply_claimed(run, claim)).await.map(Some)
}
