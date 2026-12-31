use core::{mem::take, time::Duration};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::DeviceRequest;
use futures::future::OptionFuture;
use itertools::{Either, Itertools};
use nonempty_collections::{NEBTreeSet, NEVec};
use oci_spec::image::Arch;
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana::machine::Machine;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference};
use zirbana_compute::offers::Offering;
use zirbana_docker::ProjectClient;
use zirbana_placement::candidates::Copies;
use zirbana_placement::inventory::Evidence;
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::scheduling::Unmet;
use zirbana_placement::selection::Change;
use zirbana_placement::{PlacementConflict, PlanError};
use zirbana_rollouts::autoscaling::Desired;

use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::application::copies::{Awaited, Converged, Convergence, Part, Update, Waiting};
use crate::application::{ContainerHost, Platform};
use crate::errors::{Cause, refused};
use crate::grants::Grants;
use crate::host::each;
use crate::machines::hosts::{Engine, Facts, Provision};
use crate::machines::servers;
use crate::network::connectivity::hosts::Reports;
use crate::operator::Operator;
use crate::plan::inventory::{self, Inventory, gpu_workloads};
use crate::state::Snapshot;
use crate::state::availability::Availability;
use crate::state::release::ReleaseVersion;
use crate::state::replicas::{Member, Placed};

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
                let (on, takes_work_again) = (ComputeTarget::from(machine.id.clone()), state.target(machine).takes_work_again());
                let may_run = |process: &ProcessReference| intent.run(&process.into()).is_some_and(|run| run.on.targets.contains(&on));
                let moving = state.processes().filter(|(process, replicas)| replicas.stands_on(&on) || takes_work_again && may_run(process));
                moving.map(|(process, replicas)| (process, replicas.desired)).collect()
            }
        }
    }
}

#[derive(derive_more::Deref)]
pub(crate) struct Fleet<'run> {
    #[deref(forward)]
    operator: &'run Operator<'run>,
    pub processes: BTreeSet<ProcessReference>,
    pub moves: BTreeMap<Address, Placed>,
    pub unmet: BTreeMap<Address, Unmet>,
    placement: Placement,
    inventory: Inventory,
    reached: BTreeMap<Id<{ Kind::Machine }>, Result<(Engine, BTreeMap<String, DeviceRequest>), DeploymentError>>,
    releases: BTreeMap<Id<{ Kind::App }>, Uuid>,
    sources: OnceCell<(Secrets, Grants)>,
}

impl<'run> Fleet<'run> {
    async fn open(operator: &'run Operator<'run>, state: &Snapshot, selection: Selection<'_>) -> Result<Self, DeploymentError> {
        let (run, environment) = (operator.run, operator.environment);
        let intent = state.intent(operator)?;
        let (serving, others): (Vec<_>, Vec<_>) = environment.machines.iter().partition(|machine| state.target(*machine).retains_work());
        let looking = async || Ok::<_, DeploymentError>(each(serving, run.parallel, async |machine| (machine, Box::pin(operator.look(&intent, machine, state)).await)).await);
        let (seen, reached): (Vec<_>, BTreeMap<_, _>) = run
            .bounded(looking)
            .await?
            .into_iter()
            .map(|(machine, seen)| {
                let (host, reached) = seen.map_or_else(|error| (None, Err(error)), |(facts, reached)| (Some(facts), Ok(reached)));
                let provision = host.is_none().then_some(Provision::Start);
                ((machine.id.name().clone(), inventory::Machine { provision, host, ..inventory::Machine::default() }), (machine.id.clone(), reached))
            })
            .unzip();
        let others = others.into_iter().map(|machine| {
            let provision = if state.target(machine).availability == Availability::Absent { Provision::Allocate } else { Provision::Start };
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
        let placement = operator.place(&intent, choosing(&intent, apps), operator.evidence(&inventory, &placed)).await?;
        let releases = state.apps().filter_map(|(app, _)| {
            let (_, versions) = state.versions(&app);
            Some((app, versions.candidate.or(versions.stable)?.release))
        });
        Ok(Self { operator, processes: moving.into_keys().collect(), moves, unmet, placement, inventory, reached, releases: releases.collect(), sources: OnceCell::new() })
    }

    // --- [COPIES]

    pub(super) fn engines(&self) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, &ProjectClient)> {
        self.reached.iter().filter_map(|(machine, reached)| Some((machine, &reached.as_ref().ok()?.0.docker)))
    }

    pub(super) const fn convergence<'fleet>(&'fleet self, processes: &'fleet BTreeSet<ProcessReference>) -> Convergence<'fleet, Self> {
        Convergence { platform: self, processes, placed: Some(&self.moves), .. }
    }

    fn relocated(&self, state: &Snapshot) -> BTreeSet<ProcessReference> {
        let relocated = self.relocations(state, state.replicas.values());
        state.processes().filter(|(_, replicas)| replicas.members.keys().any(|name| relocated.contains_key(name))).map(|(process, _)| process).collect()
    }

    pub(crate) async fn settle(&self, processes: &BTreeSet<ProcessReference>) -> Result<Converged, DeploymentError> { self.convergence(processes).settle().await }
}

impl Platform for Fleet<'_> {
    fn operator(&self) -> &Operator<'_> { self.operator }

    fn holds(&self, _: &Address) -> bool { false }

    fn placement(&self) -> &Placement { &self.placement }

    fn evidence(&self, state: &Snapshot) -> Evidence { self.operator.evidence(&self.inventory, state) }

    fn reports(&self) -> Reports<'_> {
        let reports = Reports::from(&self.inventory);
        Reports { starting: reports.starting.into_iter().filter(|machine| self.reached.contains_key(*machine)).collect(), ..reports }
    }

    fn addresses(&self) -> BTreeMap<Id<{ Kind::Machine }>, String> {
        self.environment.machines.iter().filter_map(|machine| Some((machine.id.clone(), Facts::host(machine, self.inventory.host(machine.id.name()))?))).collect()
    }

    fn container_host(&self, machine: &Id<{ Kind::Machine }>) -> Result<ContainerHost<'_>, DeploymentError> {
        let (machine, reached) = self.reached.get_key_value(machine).ok_or_else(|| refused(&machine.into(), "is not in service"))?;
        let (Engine { docker, daemon, observed }, devices) = reached.as_ref().map_err(DeploymentError::clone)?;
        Ok(ContainerHost { machine, docker, daemon, observed, devices, facts: self.inventory.host(machine.name()) })
    }

    fn is_placed(&self, app: &Id<{ Kind::App }>, release: &ReleaseVersion<'_>) -> bool { self.releases.get(app) == Some(&release.release) }

    async fn sources(&self, state: &Snapshot) -> Result<(&Secrets, &Grants), DeploymentError> {
        let reading = self.sources.get_or_try_init(async || {
            let granted = async { self.operator.grants(Some(state)).await.located(&self.connectivity(state)).announced(state).await };
            let (secrets, grants) = tokio::join!(Secrets::application(self, self.run, self.host), granted);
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
        let starts = |converged: &Converged, process: &ProcessReference| converged.waiting.get(process).is_some_and(|waiting| waiting.part != Part::Successor && waiting.awaited == Awaited::Time);
        let Converged { waiting, failures, .. } = self.settle_copies(Update::Rolling, unsettled, starts).await?;
        let stays = |waiting: &Waiting| waiting.part == Part::Successor || matches!(waiting.awaited, Awaited::Holder | Awaited::Machine | Awaited::Place);
        let (left, unmet): (Vec<_>, Vec<_>) = waiting.into_iter().partition(|(_, waiting)| stays(waiting));
        left.into_iter().for_each(|(process, waiting)| tracing::info!(%process, "{waiting}, so its copies there are left as they are"));
        Ok(failures.into_iter().chain(unmet.into_iter().map(|(process, waiting)| waiting.reason.at(Address::from(&process)))).collect())
    }

    pub(crate) async fn follow_addresses(&self) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        let is_bound = |member: &Member| member.addresses.is_some() && !member.ports.is_empty() || !member.paths.is_empty();
        let bound = state.copies().filter(|(.., member)| !state.is_stopped() && is_bound(member)).map(|(process, ..)| process.owner()).collect::<BTreeSet<_>>();
        if bound.is_empty() {
            return Ok(());
        }
        let following = async |fleet: &Fleet<'_>| {
            let moved = fleet.relocated(&state);
            moved.iter().for_each(|process| tracing::info!(%process, "its machine or a server it calls has another private address, so its copies are replaced"));
            let Converged { waiting, failures, .. } = fleet.settle(&moved).await?;
            let staying = waiting.into_iter().filter(|(_, waiting)| waiting.awaited == Awaited::Release);
            DeploymentError::all(staying.map(|(process, waiting)| waiting.reason.at(Address::from(&process))).chain(failures))
        };
        Box::pin(self.fleet(&state, Selection::Apps(&bound), following)).await
    }

    // --- [MACHINES]

    pub(crate) async fn relieve_copies(&self, machine: &Machine) -> Result<(), DeploymentError> {
        let (on, state) = (ComputeTarget::from(machine.id.clone()), self.state().await?);
        if state.incomplete().is_empty() && !state.replicas.values().any(|replicas| replicas.stands_on(&on)) {
            return Ok(());
        }
        let is_lost = state.target(machine).is_lost();
        let leaving = async |fleet: &Fleet<'_>| {
            let converged = fleet.settle(&fleet.processes).await?;
            let led = fleet.complete_routes(&fleet.connectivity(&state)).await;
            led.unwrap_or_else(|error| tracing::warn!(machine = %machine.id, %error, "another entrance does not carry every route yet"));
            let unplaced = fleet.unmet.iter().filter(|_| is_lost);
            let unplaced = unplaced.map(|(process, short)| format!("{process} has a place for {} of {} copies: {}", short.placed, short.desired, short.limits.iter().format("; ")));
            Ok((converged.waiting()?, unplaced.collect_vec()))
        };
        let (waiting, unplaced) = Box::pin(self.fleet(&state, Selection::Machine(machine), leaving)).await?;
        let (state, told) = (self.state().await?, if is_lost { Awaited::Place } else { Awaited::Preparation });
        let is_uneven_elsewhere = |process: &ProcessReference| state.process(process).is_some_and(|process| !process.is_even_beside(&on));
        let waiting = waiting.into_iter().filter(|(_, waiting)| waiting.part != Part::Successor && waiting.awaited < told);
        let waiting = waiting.filter(|(process, waiting)| is_lost || waiting.awaited != Awaited::Machine || is_uneven_elsewhere(process)).map(|(process, waiting)| format!("{process} {waiting}"));
        DeploymentError::all(waiting.chain(unplaced).chain(state.left_on(&on)).map(DeploymentError::waiting))
    }

    pub(crate) async fn return_copies(&self, machine: &Machine, down: &mut BTreeMap<Address, String>) -> Result<(), DeploymentError> {
        let (on, state) = (ComputeTarget::from(machine.id.clone()), self.state().await?);
        if state.incomplete().is_empty() && state.replicas.is_empty() {
            return Ok(());
        }
        let returning = async |fleet: &Fleet<'_>| {
            let connectivity = fleet.connectivity(&state);
            let shut_out = state.processes().map(|(process, _)| process).filter(|process| connectivity.unruled(&process.into(), zirbana_firewall::Change::Open).next().is_some());
            let processes = fleet.processes.iter().cloned().chain(shut_out).chain(fleet.relocated(&state)).filter(|process| !down.contains_key(&Address::from(process)));
            let Converged { waiting, failures, .. } = fleet.settle(&processes.collect()).await?;
            let joined = fleet.environment.clusters.iter().filter(|cluster| cluster.members().any(|member| *member == machine.id));
            let led = [fleet.complete_routes(&connectivity).await, DeploymentError::settled(joined.map(async |cluster| fleet.republish(&connectivity, &cluster.id).await)).await];
            let waiting = waiting.into_iter().filter(|(_, waiting)| waiting.part != Part::Successor && waiting.awaited <= Awaited::Answer).map(|(process, waiting)| format!("{process} {waiting}"));
            Ok((waiting.collect_vec(), failures, DeploymentError::collected::<_, ()>(led)))
        };
        let (waiting, failures, led) = Box::pin(self.fleet(&state, Selection::Machine(machine), returning)).await?;
        let state = self.state().await?;
        let is_short = |process: &Address| ProcessReference::try_from(process).is_ok_and(|process| state.process(&process).is_some_and(|process| process.is_short(&on)));
        let (absent, others): (Vec<_>, Vec<_>) = failures.into_iter().partition_map(|failure| {
            let process = failure.causes().find_map(Cause::part).filter(is_short);
            match process {
                Some(process) => {
                    let reason = failure.reason_at(&process).to_string();
                    Either::Left((process, reason))
                }
                None => Either::Right(failure),
            }
        });
        down.extend(absent);
        others.into_iter().for_each(|error| tracing::warn!(machine = %machine.id, %error, "copies elsewhere do not start while a machine takes work again"));
        let is_awaited = state.target(machine).is_open_to_visitors() && !state.lacking(&machine.id).is_empty();
        let unled = led.err().map(|error| error.to_string());
        unled.iter().filter(|_| !is_awaited).for_each(|error| tracing::warn!(machine = %machine.id, %error, "another entrance does not carry every route yet"));
        DeploymentError::all(waiting.into_iter().chain(unled.filter(|_| is_awaited)).chain(state.left_on(&on)).map(DeploymentError::waiting))
    }

    // --- [LOOKS]

    async fn look(&self, intent: &Intent, machine: &Machine, state: &Snapshot) -> Result<(Facts, (Engine, BTreeMap<String, DeviceRequest>)), DeploymentError> {
        let workloads = gpu_workloads(&self.project, intent, &machine.id);
        let (facts, reached) = Box::pin(self.observe_host(self.client(machine, state).await?, Some(&workloads))).await?;
        let engine = reached.engine.ok_or_else(|| servers::unsupported(machine, "its Docker does not answer"))?;
        let devices = facts.accelerators().map(|accelerators| accelerators.inventory.claim(&workloads)).transpose();
        let devices = devices.map_err(|error| DeploymentError::from(error).at(&machine.id))?.unwrap_or_default();
        Ok((facts, (engine, devices)))
    }

    // --- [MOVES]

    async fn solve_moves(
        &self,
        intent: &Intent,
        inventory: &Inventory,
        state: &Snapshot,
        moving: &BTreeMap<ProcessReference, Desired>,
    ) -> Result<(BTreeMap<Address, Placed>, BTreeMap<Address, Unmet>), DeploymentError> {
        let mut evidence = self.moving_evidence(inventory, state, moving);
        let stands = |on: &ComputeTarget| state.target(on).accepts_work() || state.target(on).takes_work_again();
        let is_everywhere = |process: &Address| intent.run(process).is_some_and(|run| run.on.copies == Copies::Each && run.on.targets.iter().any(stands));
        for process in moving.keys().map(Address::from).filter(is_everywhere) {
            evidence.workloads.entry(process).and_modify(|known| *known = take(known).standing(stands));
        }
        let apps = moving.keys().map(|process| &process.app).unique();
        let supported = each(apps, self.run.parallel, async |app| (app, self.release_architectures(inventory, state, app).await)).await;
        for machine in &self.environment.machines {
            let (on, seen) = (ComputeTarget::from(machine.id.clone()), inventory.machines.get(machine.id.name()));
            let is_open = state.target(machine).accepts_work();
            let unprepared = moving.keys().filter(|reference| is_open && state.process(reference).is_some_and(|process| process.unprepared(&on).is_some())).map(Address::from);
            let unsupported = supported.iter().filter(|(_, known)| !known.is_empty() && seen.is_some_and(|machine| !machine.runs(known))).map(|(app, _)| Address::from(*app));
            evidence.machines.entry(machine.id.clone()).or_default().incompatible.extend(unprepared.chain(unsupported));
        }
        let unplaced = |(process, desired): (&ProcessReference, &Desired), conflicts: &NEVec<PlacementConflict>| {
            let address = Address::from(process);
            let placed = state.replicas_of(&address).places.values().sum();
            (address, Unmet { desired: desired.copies, placed, limits: conflicts.iter().cloned().collect() })
        };
        let schedule = intent.schedule(&self.view, choosing(intent, moving.keys().map(Address::from).collect()), evidence);
        let solving = self.run.solve(schedule).await;
        if let Err(error) = &solving
            && let Some(PlanError::Conflicts(conflicts)) = error.find()
        {
            return Ok((BTreeMap::new(), moving.iter().map(|moving| unplaced(moving, conflicts)).collect()));
        }
        let solved = solving?;
        let moves = moving.iter().filter_map(|(process, desired)| {
            let address = Address::from(process);
            let replicas = state.replicas.get(&address).filter(|_| !solved.refused.contains_key(&address))?;
            let assignment = &solved.run(&address)?.on;
            let copies = solved.desired(&address);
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
        let known = holders.map(|host| host.machine.platform.architecture.clone()).collect::<Vec<_>>();
        if inventory.machines.values().all(|machine| machine.runs(&known)) {
            return known;
        }
        let resolving = self.run.bounded(async || {
            let registry = self.registry()?;
            let published = contents.registry_images(images.values().unique()).map(async |reference| Ok::<_, DeploymentError>(registry.resolve(&reference).await?.architectures()));
            DeploymentError::settled::<_, Vec<_>>(published).await
        });
        let published = resolving.await.inspect_err(|error| tracing::warn!(%app, %error, "the registry does not say on which architectures the image runs, so copies go to those that have it"));
        known.into_iter().chain(published.unwrap_or_default().into_iter().flatten()).collect()
    }
}

fn choosing(intent: &Intent, chosen: BTreeSet<Address>) -> Change {
    Change { chosen: NEBTreeSet::try_from_set(chosen.into_iter().filter(|address| intent.dependencies.declares(address)).collect()), .. }
}
