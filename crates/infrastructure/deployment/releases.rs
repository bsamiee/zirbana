use core::fmt;
use core::net::SocketAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use itertools::chain;
use oci_spec::image::Digest;
use serde::Serialize;
use tokio::time::Instant;
use zirbana::machine::Machine;
use zirbana::machine::assets::Asset;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Producer, Segment};
use zirbana_provisioning::execution;
use zirbana_provisioning::graph::{Wait, waiting};
use zirbana_provisioning::record::Request;
use zirbana_state::Scope;
use zirbana_state::records::Fingerprint;

use self::rollouts::{CopyStatus, OpenRollout, Paused};
use crate::application::image::ReleasedImage;
use crate::continuity::writers;
use crate::errors::{failure::report, refused};
use crate::host::boxed;
use crate::notes::Note;
use crate::operator::{Claimed, Context, Operator};
use crate::plan::report::Plan;
use crate::plan::{Cut, Extent, ReleaseRequest, Review};
use crate::state::availability::Availability;
use crate::state::release::Contents;
use crate::state::volumes::VolumeEntry;
use crate::state::work::{Infrastructure, Outputs, Receipt, steps::StepKind};
use crate::state::{DeploymentIdentity, Snapshot, claimed, environment_address};
use crate::{DeploymentError, Stale};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod apply;
pub mod delivery;
pub(crate) mod fleet;
pub mod machines;
pub mod redeployment;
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

#[report(Default)]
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
    pub const fn is_complete(&self) -> bool { self.unfinished.is_empty() && self.failures.is_empty() }
    pub fn rolling(&self) -> impl Iterator<Item = (&Address, &OpenRollout)> { self.unfinished.iter().filter_map(|(address, unfinished)| Some((address, &**unfinished.try_as_rolling_ref()?))) }
    pub fn errors(&self) -> impl Iterator<Item = &DeploymentError> { self.unfinished.values().filter_map(Unfinished::try_as_failed_ref).chain(&self.failures) }

    pub fn withheld(&self) -> impl Iterator<Item = (&Address, &BTreeMap<Producer, Wait>)> {
        self.unfinished.iter().filter_map(|(address, unfinished)| Some((address, unfinished.try_as_withheld_ref()?)))
    }

    pub fn into_errors(self) -> impl Iterator<Item = DeploymentError> {
        let unfinished = self.unfinished.into_iter().filter_map(|(address, unfinished)| match unfinished {
            Unfinished::Failed(error) => Some(error.at(address)),
            Unfinished::Rolling(rollout) => rollout.is_paused().then(|| DeploymentError::from(Paused(*rollout)).at(address)),
            Unfinished::Withheld(_) => None,
        });
        unfinished.chain(self.failures)
    }
}

#[report(strum::EnumTryAs, derive_more::Display)]
pub enum Unfinished {
    Failed(DeploymentError),
    #[display("{}", waiting(_0))]
    Withheld(BTreeMap<Producer, Wait>),
    Rolling(Box<OpenRollout>),
}

impl From<execution::Unfinished<Infrastructure>> for Unfinished {
    fn from(unfinished: execution::Unfinished<Infrastructure>) -> Self {
        match unfinished {
            execution::Unfinished::Failed(error) => Self::Failed(error),
            execution::Unfinished::Withheld(needs) => Self::Withheld(needs.into_iter().map(|(needed, wait)| (needed.into(), wait)).collect()),
        }
    }
}

#[report]
pub struct MachineApplied {
    pub host: String,
    pub services: Vec<PublishedService>,
    pub processes: Vec<CopyStatus>,
}

#[report]
pub struct PublishedService {
    pub instance: Name,
    pub port: NonZero<u16>,
    pub endpoint: SocketAddr,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub async fn apply(&self, request: impl Into<ReleaseRequest>) -> Result<Applied, DeploymentError> {
        let (request, mut outdated) = (request.into(), None);
        loop {
            let intended = boxed(|| self.intended(request.clone())).await?;
            let proposal = boxed(|| self.plan(&intended, Review::default())).await?;
            let failure = match boxed(|| proposal.apply()).await {
                Err(failure) if request.basis.is_none() && failure.only::<Stale>().is_some() => failure,
                applied => break applied,
            };
            if outdated.get_or_insert_with(Instant::now).elapsed() >= self.partition().await?.lease {
                break Err(failure);
            }
            tracing::info!(environment = %self.name(), reason = %failure, "plans again, as nothing of the outdated plan has begun");
        }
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
}

impl Claimed<'_> {
    pub(crate) async fn converge_machine(&self, machine: &Machine, opens_entrance: bool) -> Result<Outcome, DeploymentError> {
        let state = self.state();
        let target = state.target(machine);
        if target.is_down() || target.availability == Availability::Absent {
            return Ok(Outcome::default());
        }
        let intended = self.restored(&state)?;
        let waiting = self.waiting_writers(&state)?;
        let recorded = self.with_document(&intended.document)?;
        let declared = state.intent(&recorded)?.dependencies;
        let awaited = state.condition(machine.id.name()).awaiting.iter().filter_map(|(data, archive)| Some((data.instance()?, &archive.owners)));
        let restoring = awaited.flat_map(|(instance, owners)| owners.iter().cloned().chain([state.services.address(instance)])).filter(|part| declared.declares(part));
        let programs = state.programs_on(&machine.id).filter(|program| target.retains_work() && declared.declares(program) && !waiting.contains(program));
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

    async fn fetch_candidates(&self, machine: &Machine) -> Result<BTreeMap<Address, DeploymentError>, DeploymentError> {
        let (on, state) = (ComputeTarget::from(machine.id.clone()), Context::state(self).await?);
        let runs_here = |app: &Id<{ Kind::App }>| state.processes().any(|(process, replicas)| process.app == *app && replicas.stands_on(&on));
        let open = state.rolling_apps().filter(runs_here).filter_map(|app| Some((Address::from(&app), state.versions(&app).1.candidate?)));
        let fetching = open.map(async |(app, candidate)| {
            let fetching = async || {
                let (registry, docker) = (self.registry()?, self.docker(machine, &state).await?);
                let (platform, released) = (docker.daemon().await?.platform, ReleasedImage { project: &self.project, contents: candidate.contents, images: candidate.images, .. });
                let others = async |holder: &Id<{ Kind::Machine }>| Ok::<_, DeploymentError>(Some(self.docker(self.require(holder)?, &state).await?.docker));
                let supply = released.supply(&registry, (machine.id.name(), &platform), Some(&docker), others).await?;
                let lost = || refused(&app.child(Segment::Artifacts), format!("no machine that answers has the image of its open release, and {}", released.unstored()));
                let image = supply.ok_or_else(lost)?.provide(&docker, &platform).await?;
                docker.acquire(&image, Some(&platform)).await?;
                Ok::<_, DeploymentError>(image.digest)
            };
            let fetched = async {
                let digest = self.run.bounded(fetching).await?;
                self.record_images(&app.child(Segment::Release), candidate.contents.identity, &BTreeMap::from([(on.clone(), digest)])).await
            };
            fetched.await.err().map(|error| (app.child(Segment::Artifacts), error))
        });
        Ok(join_all(fetching).await.into_iter().flatten().collect())
    }

    async fn record_images(&self, release: &Address, identity: Fingerprint, images: &BTreeMap<ComputeTarget, Digest>) -> Result<(), DeploymentError> {
        let is_same = |request: &Request<Infrastructure>| request.work_of::<Contents>().is_some_and(|contents| contents.identity == identity);
        let recording = async |claimed: &Claimed<'_>| {
            let recorded = claimed.claim.record(release, |record| {
                if record.current.as_ref().is_some_and(is_same)
                    && let Some(Outputs::Release(running)) = record.outputs_mut().map(|outputs| &mut outputs.values)
                {
                    running.images.extend(images.clone());
                }
                if let Some(Receipt::Release(stage)) = record.open_mut().filter(|request| is_same(request)).and_then(|request| request.receipt.as_mut()) {
                    stage.running.images.extend(images.clone());
                }
            });
            Ok::<_, DeploymentError>(recorded.await?)
        };
        self.briefly([release], recording).await
    }
}
