use core::fmt;
use core::net::SocketAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::chain;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use zirbana::machine::Machine;
use zirbana::machine::assets::Asset;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Producer, Segment};
use zirbana_provisioning::execution;
use zirbana_provisioning::graph::{Wait, waiting};
use zirbana_state::{Scope, StateFailure};

use self::rollouts::{CopyStatus, OpenRollout, Paused};
use crate::continuity::writers;
use crate::host::boxed;
use crate::operator::{Claimed, Operator};
use crate::plan::notes::Note;
use crate::plan::report::Plan;
use crate::plan::{Cut, Extent, ReleaseRequest, Review};
use crate::state::availability::Availability;
use crate::state::volumes::VolumeEntry;
use crate::state::work::steps::StepKind;
use crate::state::{DeploymentIdentity, Snapshot, claimed, environment_address};
use crate::{DeploymentError, Stale};

// --- [MODULES] -------------------------------------------------------------------------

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
        self.unfinished.iter().filter_map(|(address, unfinished)| Some((address, unfinished.try_as_withheld_ref()?)))
    }

    pub fn rolling(&self) -> impl Iterator<Item = (&Address, &OpenRollout)> { self.unfinished.iter().filter_map(|(address, unfinished)| Some((address, &**unfinished.try_as_rolling_ref()?))) }

    pub fn errors(&self) -> impl Iterator<Item = &DeploymentError> { self.unfinished.values().filter_map(Unfinished::try_as_failed_ref).chain(&self.failures) }

    pub fn into_errors(self) -> impl Iterator<Item = DeploymentError> {
        let unfinished = self.unfinished.into_iter().filter_map(|(address, unfinished)| match unfinished {
            Unfinished::Failed(error) => Some(error.at(address)),
            Unfinished::Rolling(rollout) => rollout.is_paused().then(|| DeploymentError::from(Paused(*rollout)).at(address)),
            Unfinished::Withheld(_) => None,
        });
        unfinished.chain(self.failures)
    }
}

#[derive(Debug, Serialize, Deserialize, strum::EnumTryAs, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Unfinished {
    Failed(DeploymentError),
    Withheld(BTreeMap<Producer, Wait>),
    Rolling(Box<OpenRollout>),
}

impl From<execution::Unfinished<Address, DeploymentError>> for Unfinished {
    fn from(unfinished: execution::Unfinished<Address, DeploymentError>) -> Self {
        match unfinished {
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
    pub processes: Vec<CopyStatus>,
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PublishedService {
    pub instance: Name,
    pub port: NonZero<u16>,
    pub endpoint: SocketAddr,
}

impl fmt::Display for Applied {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { plan, outcome: outcome @ Outcome { released, removed, machines, notes, .. } } = self;
        write!(out, "{plan}")?;
        for (machine, applied) in machines {
            for PublishedService { instance, port, endpoint } in &applied.services {
                writeln!(out, "{machine} {instance} port {port} at {endpoint} on {}", applied.host)?;
            }
            applied.processes.iter().try_for_each(|copy| writeln!(out, "{machine} {copy} on {}", applied.host))?;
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
    pub async fn apply(&self, request: impl Into<ReleaseRequest>) -> Result<Applied, DeploymentError> {
        let (request, mut outdated) = (request.into(), None);
        loop {
            let intended = boxed(|| self.intended(request.clone())).await?;
            let proposal = boxed(|| self.plan(&intended, Review::default())).await?;
            let failure = match boxed(|| proposal.apply()).await {
                Err(failure) if request.basis.is_none() && (failure.only::<Stale>().is_some() || matches!(failure.only(), Some(StateFailure::Changed { .. }))) => failure,
                applied => break applied,
            };
            if outdated.get_or_insert_with(Instant::now).elapsed() >= self.partition().await?.lease {
                break Err(failure);
            }
            tracing::info!(environment = %self.name(), reason = %failure, "plans again, as nothing of the outdated plan has begun");
        }
    }

    // --- [MACHINES]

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
}

impl Claimed<'_> {
    pub(crate) async fn converge_machine(&self, machine: &Machine, opens_entrance: bool) -> Result<Outcome, DeploymentError> {
        let state = self.state();
        let retains = match state.target(machine).availability {
            Availability::Absent | Availability::Off { .. } | Availability::Lost { .. } => return Ok(Outcome::default()),
            Availability::Ordered { .. } => false,
            Availability::Active | Availability::Cordoned { .. } => true,
        };
        let intended = self.restored(&state)?;
        let waiting = self.waiting_writers(&state)?;
        let recorded = self.with_document(&intended.document)?;
        let declared = state.intent(&recorded)?.dependencies;
        let awaited = state.condition(machine.id.name()).awaiting.iter().filter_map(|(data, archive)| Some((data.instance()?, &archive.owners)));
        let restoring = awaited.flat_map(|(instance, owners)| owners.iter().cloned().chain([state.services.address(instance)])).filter(|part| declared.declares(part));
        let programs = state.programs_on(&machine.id).filter(|program| retains && declared.declares(program) && !waiting.contains(program));
        let workloads = programs.chain(restoring).collect();
        let cut = Cut { machine: &machine.id, workloads: &workloads, scope: self.claim.scope(), opens_entrance };
        let proposal = Box::pin(self.plan(&intended, Review { extent: Extent::Machine(cut), .. })).await?;
        let outcome = Box::pin(proposal.apply_claimed(self)).await?.outcome;
        let unfetched = Box::pin(self.fetch_candidates(machine)).await?.into_iter().map(|(artifacts, error)| (artifacts, Unfinished::Failed(error)));
        Ok(Outcome { unfinished: outcome.unfinished.into_iter().chain(unfetched).collect(), ..outcome })
    }

    pub(crate) async fn recover(&self, owners: &BTreeSet<Address>) -> Result<Option<Applied>, DeploymentError> {
        let state = self.state();
        let declared = state.intent(self)?.dependencies;
        let waiting = writers::waiting(&state, &declared);
        let rolling = state.rolling_apps().map(|app| Address::from(&app)).collect::<BTreeSet<_>>();
        let is_released = |owner: &Address| owner.kind() != Kind::App || !rolling.contains(owner) && state.work(&owner.child(Segment::Release)).is_some();
        let is_declared = |owner: &Address| match StepKind::of(owner) {
            Some(StepKind::Daemons(machine)) => self.find::<Machine>(machine).is_some(),
            _ => declared.declares(owner),
        };
        let owners = owners.iter().filter(|owner| !waiting.contains_key(*owner) && is_released(owner) && is_declared(owner)).cloned().collect::<BTreeSet<_>>();
        if owners.is_empty() {
            return Ok(None);
        }
        let intended = self.restored_apps(&state, &owners.iter().filter_map(|owner| Id::try_from(owner).ok()).collect())?;
        let proposal = Box::pin(self.plan(&intended, Review { extent: Extent::Recovery(&owners), .. })).await?;
        Box::pin(proposal.apply_claimed(self)).await.map(Some)
    }
}
