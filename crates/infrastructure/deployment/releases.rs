use core::fmt;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use itertools::{Itertools, chain};
use oci_spec::image::Digest;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use uuid::Uuid;
use zirbana::machine::Machine;
use zirbana::machine::assets::Asset;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Producer, Segment};
use zirbana_code_hosts::Commit;
use zirbana_provisioning::execution;
use zirbana_provisioning::graph::{Wait, waiting};
use zirbana_state::records::Fingerprint;
use zirbana_state::{Scope, StateFailure};

use self::fleet::Selection;
use self::rollouts::{OpenRollout, Paused};
use crate::DeploymentError;
use crate::application::Platform;
use crate::application::copies::{Converged, Waiting};
use crate::continuity::writers;
use crate::definition::target::{Apps, placement};
use crate::host::boxed;
use crate::operator::{Claimed, Operator};
use crate::plan::notes::Note;
use crate::plan::report::Plan;
use crate::plan::{Cut, Extent, Purpose, Review};
use crate::state::availability::{Availability, Vacancy};
use crate::state::replicas::{Member, Replicas, Service};
use crate::state::volumes::VolumeEntry;
use crate::state::work::steps::StepKind;
use crate::state::{DeploymentIdentity, Snapshot, claimed, environment_address};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod addresses;
pub(crate) mod apply;
mod candidates;
pub mod delivery;
pub(crate) mod fleet;
pub mod machines;
pub mod redeployment;
mod retention;
pub mod reviews;
pub mod rollouts;
pub mod runs;
pub(crate) mod versions;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Applied {
    pub plan: Plan,
    #[serde(flatten)]
    pub outcome: Outcome,
}

#[derive(Debug, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub release: Option<DeploymentIdentity>,
    pub released: BTreeSet<Name>,
    pub removed: BTreeSet<Name>,
    pub machines: BTreeMap<Name, MachineApplied>,
    pub notes: Vec<Note>,
    pub unfinished: BTreeMap<Address, Unfinished>,
    pub failures: Vec<DeploymentError>,
}

impl Outcome {
    pub(crate) fn of(unfinished: BTreeMap<Address, execution::Unfinished<Address, DeploymentError>>, ended: Option<DeploymentError>) -> Self {
        Self { unfinished: unfinished.into_iter().map(|(address, unfinished)| (address, unfinished.into())).collect(), failures: ended.into_iter().collect(), ..Self::default() }
    }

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

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Unfinished {
    Pending(DeploymentError),
    Failed(DeploymentError),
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

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MachineApplied {
    pub host: String,
    pub services: Vec<PublishedService>,
    pub processes: Vec<Launch>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Launch {
    pub reference: ProcessReference,
    pub target: Option<ComputeTarget>,
    pub replica: Option<NonZero<usize>>,
    pub copies: NonZero<usize>,
    pub id: String,
    pub release: Option<Uuid>,
    pub port: Option<NonZero<u16>>,
    #[schemars(with = "String")]
    pub image: Digest,
    #[schemars(with = "Option<String>")]
    pub endpoint: Option<SocketAddr>,
}

impl fmt::Display for Launch {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { reference, replica, image, endpoint, .. } = self;
        write!(out, "{reference}")?;
        replica.iter().try_for_each(|replica| write!(out, " replica {replica}"))?;
        write!(out, " ready")?;
        endpoint.iter().try_for_each(|endpoint| write!(out, " at {endpoint}"))?;
        write!(out, " ({image})")
    }
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PublishedService {
    pub instance: Name,
    pub port: NonZero<u16>,
    pub endpoint: SocketAddr,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Terms {
    pub source: Option<Commit> = None,
    pub restores: Option<Uuid> = None,
    pub publication: Option<Uuid> = None,
    pub expected: Option<Fingerprint> = None,
}

impl Terms {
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
        notes.iter().filter(|note| !plan.inventory.notes.contains(note)).try_for_each(|note| writeln!(out, "note: {note}"))?;
        outcome.rolling().try_for_each(|(address, rollout)| writeln!(out, "{address}: {rollout}"))?;
        outcome.withheld().filter(|(address, _)| !plan.awaiting_restore.contains_key(*address)).try_for_each(|(address, needs)| match needs.first_key_value() {
            Some(_) => writeln!(out, "{address} {}", waiting(needs)),
            None => writeln!(out, "{address} is pending, as the run ended first"),
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub async fn apply(&self, apps: &Apps) -> Result<Applied, DeploymentError> {
        let mut outdated = None;
        loop {
            let intended = boxed(|| self.intended()).await?;
            let proposal = boxed(|| self.plan(&intended, apps)).await?;
            let failure = match boxed(|| proposal.apply()).await {
                Err(failure @ (DeploymentError::Store(StateFailure::Changed { .. }) | DeploymentError::Stale { .. })) => failure,
                applied => break applied,
            };
            if outdated.get_or_insert_with(Instant::now).elapsed() >= self.partition().await?.lease {
                break Err(failure);
            }
            tracing::info!(environment = %self.name(), reason = %failure, "plans again, as nothing of the outdated plan has begun");
        }
    }

    // --- [MACHINES]

    pub(crate) async fn converge_copies_on(&self, machine: &Machine) -> Result<Vacancy, DeploymentError> {
        let (on, state) = (ComputeTarget::from(machine.id.clone()), self.state().await?);
        let is_returning = state.availability(machine).is_returning();
        let (is_arriving, is_lost) = (is_returning || state.takes_work_again(&machine.id), state.is_lost(machine.id.name()));
        let is_incomplete = !state.incomplete().is_empty();
        if !is_incomplete && !state.replicas.values().any(|replicas| is_arriving || replicas.stands_on(&on)) {
            return Ok(Vacancy::Ready);
        }
        let converging = self.fleet(&state, Selection::Machine(machine), async |fleet| {
            let unended = OptionFuture::from(is_returning.then(|| fleet.end_unrecorded(&state, &on))).await.transpose()?.flatten();
            if let Some(waiting) = unended {
                return Ok((vec![format!("{on} {waiting}")], Vec::new(), None));
            }
            let connectivity = fleet.connectivity(&state);
            let is_reported = |machine: &Id<{ Kind::Machine }>| fleet.running(&machine.clone().into()).is_some();
            let has_moved = |replicas: &Replicas| replicas.members.values().any(|member| connectivity.relocation(member, is_reported).is_some());
            let is_shut_out = |(process, replicas): &(&Address, &Replicas)| is_arriving && (has_moved(replicas) || !connectivity.unruled(process, zirbana_firewall::Change::Open).is_empty());
            let shut_out = state.replicas.iter().filter(is_shut_out).filter_map(|(process, _)| ProcessReference::try_from(process).ok());
            let Converged { waiting, failures, .. } = fleet.settle(&fleet.processes.iter().cloned().chain(shut_out).collect()).await?;
            let clusters = &fleet.environment.clusters;
            let completing = (is_incomplete || !clusters.is_empty()).then(|| Box::pin(fleet.complete_routes(&connectivity)));
            let incomplete = OptionFuture::from(completing).await.and_then(Result::err);
            let joined = clusters.iter().find(|cluster| is_arriving && cluster.members().any(|member| *member == machine.id));
            let renewed = OptionFuture::from(joined.map(|cluster| Box::pin(fleet.republish(&connectivity, &cluster.id)))).await.and_then(Result::err);
            let resolves = |waiting: &Waiting| match waiting {
                Waiting::Claimed(_) | Waiting::Starting { .. } | Waiting::Former { source: None, .. } | Waiting::Running(_) | Waiting::Silent(_) => true,
                Waiting::Unavailable { .. } | Waiting::Former { source: Some(_), .. } => !is_arriving,
                Waiting::Unprepared { .. } => is_lost,
                Waiting::Short { .. } | Waiting::Outdated { .. } => false,
            };
            let waiting = waiting.iter().filter(|(_, waiting)| resolves(waiting)).map(|(process, waiting)| format!("{process} {waiting}"));
            let unplaced = fleet.unmet.iter().filter(|_| is_lost);
            let unplaced = unplaced.map(|(process, short)| format!("{process} has a place for {} of {} copies: {}", short.placed, short.desired, short.limits.iter().format("; ")));
            Ok((waiting.chain(unplaced).collect(), failures, incomplete.or(renewed)))
        });
        let (waiting, failures, unled) = Box::pin(converging).await?;
        match DeploymentError::all(failures) {
            Err(failure) if is_arriving => tracing::warn!(machine = %machine.id, error = %Report::new(failure), "copies do not start on a machine that takes work again"),
            failed => failed?,
        }
        let state = self.state().await?;
        let is_awaited = state.is_open_to_visitors(&machine.id) && !state.lacking(&machine.id).is_empty();
        let unled = unled.map(|error| Report::new(error).to_string());
        unled.iter().filter(|_| !is_awaited).for_each(|error| tracing::warn!(machine = %machine.id, %error, "another entrance does not carry every route yet"));
        let staying = state.replicas.iter().filter(|_| state.availability(machine).retains_work() && !is_returning).filter_map(|(process, replicas)| {
            let stays = |member: &Member| match member.service {
                Service::Leaving { until } => Some(format!("a copy of {process} drains until {until}")),
                Service::Serving if !replicas.places.contains_key(&on) => Some(format!("a copy of {process} still serves there")),
                Service::Starting { .. } | Service::Serving | Service::Stopped => None,
            };
            replicas.members.values().filter(|member| member.on == on).find_map(stays)
        });
        Ok(waiting.into_iter().chain(unled.filter(|_| is_awaited)).chain(staying).map(|reason| Vacancy::Waiting { reason }).collect())
    }

    pub(crate) fn scope_of(&self, state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> Scope {
        let recorded = state.records.keys().filter(|address| matches!(StepKind::of(address), Some(StepKind::Mesh(_))) || state.stands_on(address, machine)).map(claimed);
        let attached = self.environment.assets().filter(|asset| asset.attachment() == Some(machine)).map(Asset::address);
        let instances = state.stored().filter(|(_, home)| *home == machine.name()).map(|(instance, _)| state.services.address(instance));
        let volumes = state.volumes.stored_on(machine.name()).map(VolumeEntry::owner);
        let written = chain!([Address::from(machine)], recorded, attached, instances, volumes);
        Scope::write(written).reading([environment_address(), Segment::Artifacts.into()])
    }
}

impl Snapshot {
    pub(crate) fn programs_on<'state>(&'state self, machine: &'state Id<{ Kind::Machine }>) -> impl Iterator<Item = Address> + 'state {
        self.records.keys().filter(move |address| self.stands_on(address, machine)).filter_map(|address| match StepKind::of(address)? {
            StepKind::ServerRuntime(server) => Some(StepKind::Server(server).into()),
            StepKind::Container(_) | StepKind::Daemon(_) => Some(address.clone()),
            _ => None,
        })
    }

    fn launches(&self, app: &Id<{ Kind::App }>) -> Vec<Launch> {
        let images = self.versions(app).1.stable;
        let own = self.replicas.iter().filter_map(|(process, replicas)| Some((ProcessReference::try_from(process).ok().filter(|process| process.app == *app)?, replicas)));
        let copies = own.flat_map(|(process, replicas)| replicas.serving().map(move |(name, member)| (process.clone(), name, member)));
        let launched = copies.filter_map(|(reference, name, member)| {
            let (port, published) = member.ports.iter().next().map(|(port, published)| (*port, *published)).unzip();
            Some(Launch {
                reference,
                target: Some(member.on.clone()),
                replica: member.copies.number(),
                copies: NonZero::new(member.copies.count())?,
                id: member.container(name).to_owned(),
                release: Some(member.release),
                port,
                image: images?.images.get(&member.on)?.clone(),
                endpoint: published.map(|published: NonZero<u16>| (Ipv4Addr::LOCALHOST, published.get()).into()),
            })
        });
        launched.collect()
    }
}

impl Claimed<'_> {
    pub(crate) async fn converge_machine(&self, machine: &Machine) -> Result<Outcome, DeploymentError> {
        let state = self.state();
        let retains = match state.availability(machine) {
            Availability::Absent | Availability::Off { .. } | Availability::Lost { .. } => return Ok(Outcome::default()),
            Availability::Ordered { .. } => false,
            Availability::Active | Availability::Cordoned { .. } => true,
        };
        let intended = self.restored(&state)?;
        let waiting = self.waiting_writers(&state)?;
        let recorded = self.with_document(&intended.document)?;
        let declared = placement(recorded.document, recorded.environment, &state.native())?.dependencies;
        let awaited = state.condition(machine.id.name()).into_iter().flat_map(|condition| &condition.awaiting).filter_map(|(data, archive)| Some((data.instance()?, &archive.owners)));
        let restoring = awaited.flat_map(|(instance, owners)| owners.iter().cloned().chain([state.services.address(instance)])).filter(|part| declared.declares(part));
        let programs = state.programs_on(&machine.id).filter(|program| retains && declared.declares(program) && !waiting.contains(program));
        let workloads = programs.chain(restoring).collect();
        let cut = Cut { machine: &machine.id, workloads: &workloads, scope: self.claim.scope() };
        let proposal = Box::pin(self.plan(&intended, Review { extent: Extent::Machine(cut), purpose: Purpose::Restore(None), .. })).await?;
        let outcome = Box::pin(proposal.apply_claimed(self)).await?.outcome;
        let unfetched = Box::pin(self.fetch_candidates(machine)).await?.into_iter().map(|(artifacts, error)| (artifacts, Unfinished::Failed(error)));
        Ok(Outcome { unfinished: outcome.unfinished.into_iter().chain(unfetched).collect(), ..outcome })
    }

    pub(crate) async fn recover(&self, owners: &BTreeSet<Address>) -> Result<Option<Applied>, DeploymentError> {
        let state = self.state();
        let declared = placement(self.document, self.environment, &state.native())?.dependencies;
        let waiting = writers::waiting(&state, &declared);
        let rolling = state.rolling_apps().map(|app| Address::from(&app)).collect::<BTreeSet<_>>();
        let is_released = |owner: &Address| owner.kind() != Kind::App || !rolling.contains(owner) && state.work(&owner.child(Segment::Release)).is_some();
        let is_declared = |owner: &Address| match StepKind::of(owner) {
            Some(StepKind::Daemons(machine)) => self.environment.machines.iter().any(|on| on.id.name() == machine),
            _ => declared.declares(owner),
        };
        let owners = owners.iter().filter(|owner| !waiting.contains_key(*owner) && is_released(owner) && is_declared(owner)).cloned().collect::<BTreeSet<_>>();
        if owners.is_empty() {
            return Ok(None);
        }
        let intended = self.restored_apps(&state, &owners.iter().filter_map(|owner| Id::try_from(owner).ok()).collect())?;
        let proposal = Box::pin(self.plan(&intended, Review { extent: Extent::Workloads(&owners), purpose: Purpose::Restore(None), .. })).await?;
        Box::pin(proposal.apply_claimed(self)).await.map(Some)
    }
}
