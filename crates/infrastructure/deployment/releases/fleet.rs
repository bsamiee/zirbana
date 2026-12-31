use core::num::NonZero;
use core::time::Duration;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bollard::models::DeviceRequest;
use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, NEVec};
use oci_spec::image::Arch;
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::machine::Machine;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference};
use zirbana_compute::offers::Offering;
use zirbana_docker::ProjectClient;
use zirbana_placement::inventory::Evidence;
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::scheduling::Unmet;
use zirbana_placement::selection::Change;
use zirbana_placement::{PlacementConflict, PlanError};
use zirbana_rollouts::autoscaling::Desired;
use zirbana_ssh::Client;
use zirbana_state::{Scope, StateFailure};

use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::application::copies::{Converged, Convergence, Update, Waiting};
use crate::application::{ContainerHost, Platform};
use crate::definition::target;
use crate::errors::refused;
use crate::grants::Grants;
use crate::host::each;
use crate::host::ownership::{Component, has_same_owner};
use crate::machines::hosts::{Engine, Facts, Provision, Reached};
use crate::machines::servers;
use crate::network::connectivity::hosts::Reports;
use crate::operator::Operator;
use crate::plan::inventory::{self, Inventory, gpu_workloads};
use crate::state::Snapshot;
use crate::state::availability::Availability;
use crate::state::release::ReleaseVersion;
use crate::state::replicas::Placed;

// --- [VALUES] --------------------------------------------------------------------------

const PAUSE: Duration = Duration::from_secs(2);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) enum Selection<'run> {
    Apps(&'run BTreeSet<Address>),
    Machine(&'run Machine),
    Counts { desired: &'run BTreeMap<ProcessReference, Desired>, offers: &'run BTreeMap<Id<{ Kind::MachinePool }>, Offering> },
}

impl<'run> Selection<'run> {
    fn offer(self, machine: &Machine) -> Option<&'run Offering> {
        match self {
            Self::Counts { offers, .. } => offers.get(machine.pool.as_ref()?),
            Self::Apps(_) | Self::Machine(_) => None,
        }
    }

    fn moving(self, intent: &Intent, state: &Snapshot) -> BTreeMap<ProcessReference, Desired> {
        match self {
            Self::Apps(_) => BTreeMap::new(),
            Self::Counts { desired, .. } => desired.clone(),
            Self::Machine(machine) => {
                let (on, takes_work_again) = (ComputeTarget::from(machine.id.clone()), state.takes_work_again(&machine.id));
                let may_run = |process: &Address| intent.run(process).is_some_and(|run| run.on.targets.contains(&on));
                let moving = state.replicas.iter().filter(|(process, replicas)| replicas.stands_on(&on) || takes_work_again && may_run(process));
                moving.filter_map(|(process, replicas)| Some((ProcessReference::try_from(process).ok()?, replicas.desired))).collect()
            }
        }
    }
}

struct Seen {
    connection: Client,
    engine: Engine,
    devices: BTreeMap<(ProcessReference, NonZero<usize>), DeviceRequest>,
}

#[derive(derive_more::Deref)]
pub(crate) struct Fleet<'run> {
    #[deref(forward)]
    operator: &'run Operator<'run>,
    pub processes: BTreeSet<ProcessReference>,
    pub moves: BTreeMap<Address, Placed>,
    pub unmet: BTreeMap<Address, Unmet>,
    placement: Placement,
    evidence: Evidence,
    inventory: Inventory,
    machines: BTreeMap<Id<{ Kind::Machine }>, Result<Seen, Arc<DeploymentError>>>,
    releases: BTreeMap<Id<{ Kind::App }>, Uuid>,
    sources: OnceCell<(Secrets, Grants)>,
}

impl<'run> Fleet<'run> {
    async fn open(operator: &'run Operator<'run>, state: &Snapshot, selection: Selection<'_>) -> Result<Self, DeploymentError> {
        let (run, environment) = (operator.run, operator.environment);
        let intent = target::placement(operator.document, environment, &state.native())?;
        let (serving, others): (Vec<_>, Vec<_>) = environment.machines.iter().partition(|machine| state.availability(machine).retains_work());
        let looking = async || Ok::<_, DeploymentError>(each(serving, run.parallel, async |machine| (machine, Box::pin(operator.look(&intent, machine, state)).await)).await);
        let (seen, machines): (Vec<_>, BTreeMap<_, _>) = run
            .bounded(looking)
            .await?
            .into_iter()
            .map(|(machine, seen)| {
                let (host, seen) = seen.map_or_else(|error| (None, Err(Arc::new(error))), |(facts, seen)| (Some(facts), Ok(seen)));
                let provision = host.is_none().then_some(Provision::Start);
                ((machine.id.name().clone(), inventory::Machine { provision, host, ..inventory::Machine::default() }), (machine.id.clone(), seen))
            })
            .unzip();
        let others = others.into_iter().map(|machine| {
            let provision = if state.availability(machine) == Availability::Absent { Provision::Allocate } else { Provision::Start };
            (machine.id.name().clone(), inventory::Machine { observed: selection.offer(machine).cloned(), provision: Some(provision), ..inventory::Machine::default() })
        });
        let mut inventory = Inventory::default();
        inventory.mesh = operator.declared_mesh(state, [], |_| false)?;
        inventory.machines.extend(seen.into_iter().chain(others));

        let moving = selection.moving(&intent, state);
        let solving = (!moving.is_empty()).then(|| Box::pin(operator.solve_moves(&intent, &inventory, state, &moving)));
        let (moves, unmet) = OptionFuture::from(solving).await.transpose()?.unwrap_or_default();
        let mut placed = Cow::Borrowed(state);
        for (process, Placed { desired, places }) in &moves {
            let replicas = placed.to_mut().replicas.get_mut(process);
            replicas.into_iter().for_each(|replicas| (replicas.desired, replicas.places) = (*desired, places.clone()));
        }

        let apps = match selection {
            Selection::Apps(apps) => apps.clone(),
            Selection::Machine(_) | Selection::Counts { .. } => moving.keys().map(|process| Address::from(&process.app)).collect(),
        };
        let evidence = operator.evidence(&inventory, &placed);
        let placement = operator.place(&intent, choosing(&intent, apps), evidence.clone()).await?;
        inventory.machines.retain(|name, _| machines.keys().any(|machine| machine.name() == name));
        let releases = state.apps().filter_map(|(app, _)| {
            let (_, versions) = state.versions(&app);
            Some((app, versions.candidate.or(versions.stable)?.release))
        });
        Ok(Self { operator, processes: moving.into_keys().collect(), moves, unmet, placement, evidence, inventory, machines, releases: releases.collect(), sources: OnceCell::new() })
    }

    // --- [COPIES]

    pub(super) fn engines(&self) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, &ProjectClient)> {
        self.machines.iter().filter_map(|(machine, seen)| Some((machine, &seen.as_ref().ok()?.engine.docker)))
    }

    pub(super) const fn convergence<'fleet>(&'fleet self, processes: &'fleet BTreeSet<ProcessReference>) -> Convergence<'fleet, Self> {
        Convergence { operator: self.operator, platform: self, processes, placed: Some(&self.moves), .. }
    }

    pub(crate) async fn settle(&self, processes: &BTreeSet<ProcessReference>) -> Result<Converged, DeploymentError> { self.convergence(processes).settle().await }

    pub(crate) async fn end_unrecorded(&self, state: &Snapshot, on: &ComputeTarget) -> Result<Option<Waiting>, DeploymentError> {
        let unrecorded = self.unrecorded(state, on);
        if unrecorded.is_empty() {
            return Ok(None);
        }
        let scope = Scope::write(unrecorded.keys().map(|process| Address::from(process).operation()));
        let ending = self.claimed(scope, format!("end copies on {on} that nothing records"), async |claimed| {
            let runtime = self.runtime(on, claimed.claim).await?;
            let containers = self.unrecorded(&claimed.state(), on).into_iter().filter(|(process, _)| unrecorded.contains_key(process)).flat_map(|(_, containers)| containers);
            let ended = containers.map(async |container| {
                runtime.stop(container).await?;
                runtime.discard(container).await
            });
            DeploymentError::all(join_all(ended).await.into_iter().filter_map(Result::err))
        });
        match ending.await {
            Ok(()) => Ok(None),
            Err(DeploymentError::Store(StateFailure::Held { holder, .. })) => Ok(Some(Waiting::Claimed(holder))),
            Err(error @ DeploymentError::Store(_)) => Err(error),
            Err(error) => Ok(Some(Waiting::Running(error))),
        }
    }

    fn unrecorded(&self, state: &Snapshot, on: &ComputeTarget) -> BTreeMap<ProcessReference, Vec<&str>> {
        let observed = self.container_host(on).into_iter().flat_map(|host| &host.observed.containers);
        let owned = observed.filter(|container| self.project.owns(container.labels()) && has_same_owner(container.labels(), Some(&self.project.labels())));
        let copies = owned.filter_map(|container| match Component::read(container.labels())? {
            Component::Process { process, replica: Some(_) } => Some((process, container)),
            Component::Process { replica: None, .. } | Component::Container(_) | Component::Service { .. } | Component::Ingress | Component::Tunnel(_) => None,
        });
        let unrecorded = copies.filter(|(process, container)| state.lacks_copy(process, on, |known, member| known == container.name || member.id.as_ref() == Some(&container.id)));
        grouped(unrecorded.map(|(process, container)| (process, [container.id.as_str()])))
    }
}

impl Platform for Fleet<'_> {
    fn operator(&self) -> &Operator<'_> { self.operator }

    fn placement(&self) -> &Placement { &self.placement }

    fn evidence(&self) -> Evidence { self.evidence.clone() }

    fn reports(&self) -> Reports<'_> { Reports::from(&self.inventory) }

    fn addresses(&self) -> BTreeMap<Id<{ Kind::Machine }>, String> {
        let reached = |machine: &Machine| Some(self.machines.get(&machine.id)?.as_ref().ok()?.connection.config().host.to_string());
        self.environment.machines.iter().filter_map(|machine| Some((machine.id.clone(), reached(machine).or_else(|| Reached::host(machine, None))?))).collect()
    }

    fn container_host(&self, on: &ComputeTarget) -> Result<ContainerHost<'_>, DeploymentError> {
        let machine = on.try_as_machine_ref().ok_or_else(|| refused(&on.into(), "is no machine"))?;
        let (machine, seen) = self.machines.get_key_value(machine).ok_or_else(|| refused(&on.into(), "is not in service"))?;
        let Seen { engine: Engine { docker, daemon, observed }, devices, .. } = seen.as_ref().map_err(Arc::clone)?;
        let facts = self.inventory.machines.get(machine.name()).and_then(|seen| seen.host.as_ref());
        Ok(ContainerHost { machine, docker, daemon, observed, devices, facts })
    }

    fn is_placed(&self, app: &Id<{ Kind::App }>, release: &ReleaseVersion<'_>) -> bool { self.releases.get(app) == Some(&release.release) }

    async fn sources(&self, state: &Snapshot) -> Result<(&Secrets, &Grants), DeploymentError> {
        let reading = self.sources.get_or_try_init(async || {
            let granted = async { self.operator.grants(Some(state)).await.located(&self.connectivity(state)).announced(state).await };
            let (secrets, grants) = tokio::join!(Secrets::application(self.document, Some(self.environment), self.host), granted);
            Ok::<_, DeploymentError>((secrets?, grants))
        });
        let (secrets, grants) = reading.await?;
        Ok((secrets, grants))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(crate) async fn fleet<T>(&self, state: &Snapshot, selection: Selection<'_>, work: impl AsyncFnOnce(&Fleet<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let document = self.serving_document(state, None)?;
        let operator = self.with_document(&document)?;
        let fleet = Box::pin(Fleet::open(&operator, state, selection)).await?;
        work(&fleet).await
    }

    pub(crate) async fn converge_copies(&self, state: &Snapshot, processes: &BTreeSet<ProcessReference>) -> Result<Converged, DeploymentError> {
        self.update_copies(state, processes, Update::Rolling).await
    }

    async fn update_copies(&self, state: &Snapshot, processes: &BTreeSet<ProcessReference>, update: Update) -> Result<Converged, DeploymentError> {
        if processes.is_empty() {
            return Ok(Converged::default());
        }
        let apps = processes.iter().map(|process| Address::from(&process.app)).collect();
        let updating = async |fleet: &Fleet<'_>| Convergence { update, ..fleet.convergence(processes) }.settle().await;
        Box::pin(self.fleet(state, Selection::Apps(&apps), updating)).await
    }

    pub(crate) async fn settle_copies(
        &self,
        update: Update,
        unsettled: impl Fn(&Snapshot) -> Result<BTreeSet<ProcessReference>, DeploymentError>,
        goes_on: impl Fn(&Converged, &ProcessReference) -> bool,
    ) -> Result<Converged, DeploymentError> {
        let mut told = BTreeMap::new();
        loop {
            let state = self.state().await?;
            let processes = unsettled(&state)?;
            let converged = self.update_copies(&state, &processes, update).await?;
            if !processes.iter().any(|process| goes_on(&converged, process)) {
                return Ok(converged);
            }
            let reasons = converged.waiting.iter().map(|(process, waiting)| (process.clone(), waiting.to_string())).collect::<BTreeMap<_, _>>();
            reasons.iter().filter(|(process, reason)| told.get(*process) != Some(*reason)).for_each(|(process, reason)| tracing::info!(%process, %reason, "waiting for copies"));
            told = reasons;
            self.run.pause(PAUSE).await?;
        }
    }

    pub(crate) async fn settle_apps(&self, apps: &BTreeSet<Address>) -> Result<Vec<DeploymentError>, DeploymentError> {
        let unsettled = |state: &Snapshot| Ok(self.unsettled_copies(state)?.into_iter().filter(|process| apps.contains(&Address::from(&process.app))).collect());
        let starts = |converged: &Converged, process: &ProcessReference| matches!(converged.waiting.get(process), Some(Waiting::Starting { .. } | Waiting::Former { source: None, .. }));
        let Converged { waiting, failures, .. } = self.settle_copies(Update::Rolling, unsettled, starts).await?;
        let stays = |waiting: &Waiting| matches!(waiting, Waiting::Claimed(_) | Waiting::Unavailable { .. } | Waiting::Short { .. } | Waiting::Outdated { .. });
        let (left, unmet): (Vec<_>, Vec<_>) = waiting.into_iter().partition(|(_, waiting)| stays(waiting));
        left.into_iter().for_each(|(process, waiting)| tracing::info!(%process, "{waiting}, so its copies there are left as they are"));
        Ok(failures.into_iter().chain(unmet.into_iter().map(|(process, waiting)| refused(&(&process).into(), waiting.to_string()))).collect())
    }

    async fn look(&self, intent: &Intent, machine: &Machine, state: &Snapshot) -> Result<(Facts, Seen), DeploymentError> {
        let connection = self.client(machine, state).await?;
        let workloads = gpu_workloads(&self.project, intent, &machine.id);
        let (facts, engine) = Box::pin(self.observe_host(&connection, Some(&workloads))).await?;
        let engine = engine.ok_or_else(|| servers::unsupported(machine, "its Docker does not answer"))?;
        let devices = facts.accelerators().map(|accelerators| workloads.claim(machine.id.name(), &accelerators.inventory)).transpose()?.unwrap_or_default();
        Ok((facts, Seen { connection, engine, devices }))
    }

    // --- [MOVES]

    async fn solve_moves(
        &self,
        intent: &Intent,
        inventory: &Inventory,
        state: &Snapshot,
        moving: &BTreeMap<ProcessReference, Desired>,
    ) -> Result<(BTreeMap<Address, Placed>, BTreeMap<Address, Unmet>), DeploymentError> {
        let mut evidence = self.moving_evidence(inventory, state, moving, self.evidence(inventory, state));
        let apps = moving.keys().map(|process| &process.app).unique();
        let supported = each(apps, self.run.parallel, async |app| (app, self.release_architectures(inventory, state, app).await)).await;
        for machine in &self.environment.machines {
            let (on, seen) = (ComputeTarget::from(machine.id.clone()), inventory.machines.get(machine.id.name()));
            let is_open = state.availability(machine).accepts_work();
            let unprepared = moving.keys().filter(|process| is_open && state.is_unprepared(process, &on)).map(Address::from);
            let unsupported = supported.iter().filter(|(_, known)| !known.is_empty() && seen.is_some_and(|machine| !machine.runs(known))).map(|(app, _)| Address::from(*app));
            evidence.machines.entry(machine.id.name().clone()).or_default().incompatible.extend(unprepared.chain(unsupported));
        }
        let unplaced = |(process, desired): (&ProcessReference, &Desired), conflicts: &NEVec<PlacementConflict>| {
            let address = Address::from(process);
            let placed = state.replicas.get(&address).map_or(0, |replicas| replicas.places.values().sum());
            (address, Unmet { desired: desired.copies, placed, limits: conflicts.iter().cloned().collect() })
        };
        let schedule = intent.schedule(self.environment, choosing(intent, moving.keys().map(Address::from).collect()), evidence);
        let solved = match self.run.solve(schedule).await {
            Ok(solved) => solved,
            Err(error) => {
                return match error.find() {
                    Some(PlanError::Conflicts(conflicts)) => Ok((BTreeMap::new(), moving.iter().map(|moving| unplaced(moving, conflicts)).collect())),
                    _ => Err(error),
                };
            }
        };
        let moves = moving.iter().filter_map(|(process, desired)| {
            let address = Address::from(process);
            let replicas = state.replicas.get(&address).filter(|_| !solved.refused.contains_key(&address))?;
            let assignment = &solved.run(&address)?.on;
            let copies = solved.unmet.get(&address).map_or_else(|| assignment.copies(), |unmet| unmet.desired);
            let placed = Placed { desired: Desired { copies, ..*desired }, places: assignment.occupied() };
            (placed.places != replicas.places || copies != replicas.desired.copies).then_some((address, placed))
        });
        let refused = moving.iter().filter_map(|moving| Some(unplaced(moving, solved.refused.get(&Address::from(moving.0))?)));
        Ok((moves.collect(), refused.chain(solved.unmet.clone()).collect()))
    }

    async fn release_architectures(&self, inventory: &Inventory, state: &Snapshot, app: &Id<{ Kind::App }>) -> Vec<Arch> {
        let (_, versions) = state.versions(app);
        let Some(ReleaseVersion { contents, images, .. }) = versions.candidate.or(versions.stable) else { return Vec::new() };
        let holders = images.keys().filter_map(|on| inventory.machines.get(on.try_as_machine_ref()?.name())?.host.as_ref());
        let known = holders.map(|host| host.machine.architecture.clone()).collect::<Vec<_>>();
        if inventory.machines.values().all(|machine| machine.runs(&known)) {
            return known;
        }
        let resolving = self.run.bounded(async || {
            let registry = self.registry()?;
            let published = contents.registry_images(images.values().unique()).map(async |reference| Ok::<_, DeploymentError>(registry.resolve(&reference).await?.architectures()));
            DeploymentError::collected(join_all(published).await)
        });
        let published = resolving.await.inspect_err(|error| tracing::warn!(%app, %error, "the registry does not say on which architectures the image runs, so copies go to those that have it"));
        known.into_iter().chain(published.unwrap_or_default().into_iter().flatten()).collect()
    }
}

fn choosing(intent: &Intent, chosen: BTreeSet<Address>) -> Change {
    Change { chosen: NEBTreeSet::try_from_set(chosen.into_iter().filter(|address| intent.dependencies.declares(address)).collect()), .. }
}
