use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::declaration::Lookup;
use zirbana::environment::Environment;
use zirbana::hosting::{Place, Replicas, Workload};
use zirbana::names::{Key, Name};
use zirbana::overrides::Binding;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, ProcessReference, Producer, ResourceOptions, Segment};
use zirbana::resource::connection::Capability;
use zirbana::values::View;
use zirbana_provisioning::graph::Wait;
use zirbana_provisioning::record::Request;

use super::Applied;
use super::redeployment::RedeploymentError;
use crate::DeploymentError;
use crate::definition::target::Apps;
use crate::errors::refused;
use crate::operator::Operator;
use crate::plan::{Extent, Intended, Purpose, Review};
use crate::services::postgres::schemas::applied;
use crate::state::release::{Contents, Release, ReleaseVersion, Running, without_apps};
use crate::state::work::Infrastructure;
use crate::state::work::workloads::Container;
use crate::state::{Snapshot, environment_address};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) enum Versions {
    Declared,
    Recorded { releases: BTreeMap<Name, Release>, waiting: BTreeMap<Name, Release> },
    Returning(BTreeMap<Name, Release>),
    Selected(BTreeMap<Name, Release>),
}

impl Versions {
    pub(crate) fn compose(self, document: &Document, environment: &Name, state: &Snapshot) -> Result<(Document, BTreeMap<Name, Release>), DeploymentError> {
        let (is_whole, is_counted) = (!matches!(self, Self::Selected(_)), !matches!(self, Self::Returning(_)));
        let (releases, waiting) = match self {
            Self::Declared => return Ok((document.clone(), BTreeMap::new())),
            Self::Recorded { releases, waiting } => (releases, waiting),
            Self::Returning(releases) | Self::Selected(releases) => (releases, BTreeMap::new()),
        };
        let released = releases.keys().cloned().collect::<BTreeSet<_>>();
        let held = waiting.into_iter().chain(releases).collect::<BTreeMap<_, _>>();
        let mut composed = document.clone();
        composed.apps.retain(|app| !held.contains_key(app.id.name()));
        composed.apps.extend(held.values().map(|release| release.contents.app.clone()));
        let named = composed.environments.iter_mut().find(|declared| declared.id.name() == environment).ok_or_else(|| DeploymentError::unplanned(environment))?;
        let remaining = without_apps(named, |app| is_whole || held.contains_key(app));
        let recorded = |workload: &Address| {
            let (_, replicas) = state.replicas.iter().filter(|(process, _)| is_counted && workload.contains(process)).exactly_one().ok()?;
            NonZero::new(u16::try_from(replicas.desired.copies).ok()?).map(Replicas::Count)
        };
        let place = held.values().flat_map(|release| places(&release.contents, &named.place, recorded)).collect::<Vec<_>>();
        let apps = is_whole.then(|| held.values().map(|release| release.contents.app.id.clone()).collect());
        *named = Environment { apps: apps.or_else(|| named.apps.take()), ..remaining };
        named.place.extend(place);
        for Release { contents: Contents { overrides, routes, .. }, .. } in held.values() {
            named.overrides.extend_from_slice(overrides);
            named.routes.extend_from_slice(routes);
        }
        let mut project = composed.compile()?.into_document();
        let view = View::new(&project, project.environments.require(environment)?);
        let is_foreign = |app: &App, key: &Key| matches!(view.binding(app, key), Some((_, Binding::Granted(_) | Binding::Endpoint(_))));
        let requested = project.apps.iter().filter(|app| released.contains(app.id.name()));
        let requested = requested.flat_map(|app| app.resources.iter().filter(|(key, _)| !is_foreign(app, key)).map(|(key, request)| (request, request.address(&app.id, key))));
        let mut stored = requested.filter(|(request, address)| address.kind() != Kind::Cache && request.options().is_some() && request.capabilities() != [Capability::Sender]);
        let unrecorded = stored.find(|(_, address)| state.work(address).is_none());
        unrecorded.map_or(Ok(()), |(_, address)| Err(refused(&address, "was renamed or removed after that release, and a rollback creates no empty one in its place")))?;
        project.apps = project.apps.iter().map(|app| governed(app, document, state)).collect();
        Ok((project, held))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COMPOSITION]

impl Operator<'_> {
    pub fn recorded_document(&self, state: &Snapshot) -> Result<Document, DeploymentError> { Ok(self.composed(state, state.recorded_versions()?, |_| Ok(()))?.document.into_owned()) }
    pub(crate) fn restored(&self, state: &Snapshot) -> Result<Intended<'static>, DeploymentError> { self.composed(state, state.recorded_versions()?, |named| state.pin_containers(named)) }

    pub(crate) fn serving_document(&self, state: &Snapshot, other: Option<(&Id<{ Kind::App }>, &ReleaseVersion<'_>)>) -> Result<Document, DeploymentError> {
        let releases = state.apps().filter_map(|(app, _)| {
            let (_, versions) = state.versions(&app);
            let version = other.filter(|(of, _)| **of == app).map(|(_, version)| *version).or(versions.candidate).or(versions.stable)?;
            Some((app.name().clone(), Release { contents: version.contents.clone(), running: Running { images: version.images.clone(), .. } }))
        });
        let versions = Versions::Recorded { releases: releases.collect(), waiting: BTreeMap::new() };
        Ok(self.composed(state, versions, |named| state.pin_containers(named))?.document.into_owned())
    }

    pub(super) fn restored_apps(&self, state: &Snapshot, apps: &Apps) -> Result<Intended<'static>, DeploymentError> {
        let running = state.running().into_iter().filter(|(app, _)| apps.contains(app)).collect();
        self.composed(state, Versions::Selected(state.releases_of(&running)?), |named| state.pin_containers(named))
    }

    pub(super) fn returning(&self, state: &Snapshot, chosen: &BTreeMap<Id<{ Kind::App }>, Uuid>, selected: &Apps) -> Result<Intended<'static>, DeploymentError> {
        let releases = state.releases_of(chosen)?;
        for Release { contents, running } in releases.values().filter(|release| selected.is_empty() || selected.contains(&release.contents.app.id)) {
            let mut runs = state.runs_of(&Address::from(&contents.app.id)).into_iter();
            let ran_since = runs.find(|(task, run)| running.last_runs.get(task) != Some(run));
            ran_since.map_or(Ok(()), |(task, _)| Err(RedeploymentError::UnresolvedEffects(Box::new(task))))?;
            let databases = contents.app.resources.keys().filter_map(|key| contents.app.address(key));
            let mut databases = databases.filter(|database| database.kind() == Kind::Database && state.work(database).is_some());
            let changed = databases.find(|database| contents.schema(database).is_some() != applied(state, database).is_some());
            changed.map_or(Ok(()), |owner| Err(refused(&owner, "has a declared schema either in that release or now, and not in both, so nobody recorded what that release uses there")))?;
        }
        self.composed(state, Versions::Returning(releases), |_| Ok(()))
    }

    fn composed(&self, state: &Snapshot, versions: Versions, edit: impl Fn(&mut Environment) -> Result<(), DeploymentError>) -> Result<Intended<'static>, DeploymentError> {
        let (mut document, releases) = versions.compose(self.document, self.name(), state)?;
        document.environments.iter_mut().filter(|named| named.id == self.environment.id).try_for_each(edit)?;
        Ok(Intended::restoring(state, document, releases))
    }
}

impl Snapshot {
    pub(crate) fn pin_containers(&self, named: &mut Environment) -> Result<(), DeploymentError> {
        let mut pinned = named.containers.iter_mut().filter_map(|container| Some((&mut container.image, self.work_of::<Container>(&Address::from(&container.id))?.declared.image.as_ref()?)));
        pinned.try_for_each(|(image, recorded)| {
            *image = recorded.to_string().parse()?;
            Ok(())
        })
    }

    pub(super) fn app_requests(&self) -> impl Iterator<Item = (Id<{ Kind::App }>, &Request<Infrastructure>)> {
        let current = self.apps().filter_map(|(app, record)| Some((app, record.current.as_ref()?)));
        current.chain(self.released().filter_map(|(app, request)| Some((Id::try_from(&app).ok()?, request))))
    }

    fn releases_of(&self, chosen: &BTreeMap<Id<{ Kind::App }>, Uuid>) -> Result<BTreeMap<Name, Release>, RedeploymentError> {
        let known = self.app_requests().filter(|(app, request)| chosen.get(app) == Some(&request.id));
        let known = known.filter_map(|(app, request)| Some((app.name().clone(), Release::read(request)?))).collect::<BTreeMap<_, _>>();
        let missing = chosen.iter().find(|(app, _)| !known.contains_key(app.name()));
        missing.map_or(Ok(known), |(_, id)| Err(RedeploymentError::Unknown(*id)))
    }

    fn waiting_releases(&self) -> BTreeMap<Name, Release> {
        self.waiting.values().filter_map(|waiting| Release::read(&waiting.request)).map(|release| (release.contents.app.id.name().clone(), release)).collect()
    }

    fn recorded_versions(&self) -> Result<Versions, RedeploymentError> {
        let (running, waiting) = (self.running(), self.waiting_releases());
        if running.is_empty() && waiting.is_empty() { Ok(Versions::Declared) } else { Ok(Versions::Recorded { releases: self.releases_of(&running)?, waiting }) }
    }
}

pub(super) fn governed(app: &App, document: &Document, state: &Snapshot) -> App {
    let current = document.apps.find(&app.id);
    let recorded = |address: &Address| ResourceOptions { protect: state.current(address).is_some_and(|request| request.protected), .. };
    let options = current.map_or_else(|| recorded(&Address::from(&app.id).child(Segment::Release)), |held| held.options.clone());
    let resources = app.resources.iter().map(|(key, request)| {
        let stated = current.and_then(|held| held.resources.get(key)?.options().cloned());
        (key.clone(), request.clone().managed(stated.unwrap_or_else(|| recorded(&request.address(&app.id, key)))))
    });
    App { resources: resources.collect(), options, ..app.clone() }
}

fn places(Contents { app, place, .. }: &Contents, declared: &[Place], recorded: impl Fn(&Address) -> Option<Replicas>) -> Vec<Place> {
    let own = Address::from(&app.id);
    let is_run = |workload: &Address| match workload.kind() {
        Kind::App => *workload == own,
        Kind::Process => ProcessReference::try_from(workload).is_ok_and(|reference| reference.app == app.id && app.process(&reference.process).is_some()),
        _ => app.resources.keys().any(|key| app.address(key).as_ref() == Some(workload)),
    };
    let rules = |stated: &[Place]| stated.iter().filter_map(|rule| Some((rule.workload.declared().filter(|workload| is_run(workload))?.clone(), rule.clone()))).collect::<BTreeMap<_, _>>();
    let (declared, sized) = (rules(declared), rules(place));
    let counted = app.processes().map(|(process, _)| Address::from(&ProcessReference { app: app.id.clone(), process: process.clone() }));
    let counted = counted.filter(|process| !declared.contains_key(&own) && recorded(process).is_some());
    let workloads = declared.keys().chain(sized.keys()).cloned().chain(counted).collect::<BTreeSet<_>>();
    let placed = workloads.into_iter().map(|workload| {
        let stated = declared.get(&workload);
        let replicas = match stated.map_or_default(|rule| rule.replicas.clone()) {
            count @ Replicas::Count(_) => recorded(&workload).unwrap_or(count),
            replicas @ (Replicas::Each | Replicas::Autoscale(_)) => replicas,
        };
        let size = sized.get(&workload).cloned().unwrap_or_else(|| Place { workload: Workload::Declared(workload.clone()), .. });
        Place { on: stated.and_then(|rule| rule.on.clone()), replicas, ..size }
    });
    placed.collect()
}

// --- [REPAIR]

impl Operator<'_> {
    pub async fn repair(&self, revision: Uuid) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        let Some(release) = state.releases.whole().filter(|release| state.is_operated() && release.revision.id == revision) else { return Ok(()) };
        let is_changing = state.releases.unfinished().any(|(holder, pending)| pending != release || *holder != environment_address());
        if is_changing || state.require_idle(self.name(), None).is_err() {
            return Ok(());
        }
        let (continuing, ended) = Box::pin(self.continuing(&state)).await?;
        let is_unreleased = continuing.is_empty() && state.waiting.is_empty() && ended.is_empty();
        if is_unreleased && self.apps().next().is_some() {
            return Ok(());
        }
        let is_ended = |address: &Address| ended.contains(&address.owner());
        let versions = Versions::Recorded { releases: state.releases_of(&continuing)?, waiting: state.waiting_releases() };
        let intended = self.composed(&state, versions, |named| {
            named.containers.retain(|container| !is_ended(&(&container.id).into()));
            named.daemons.retain(|daemon| !is_ended(&(&daemon.id).into()));
            named.routes.retain(|route| !route.target.declared().is_some_and(is_ended));
            named.place.retain(|rule| !matches!(&rule.workload, Workload::Declared(address) if is_ended(address)));
            state.pin_containers(named)
        })?;
        let proposal = self.plan(&intended, Review { extent: Extent::Apps(Purpose::Repair(release.revision)), expected: Some(state.fingerprint()?), .. }).await?;
        let Applied { plan, outcome } = Box::pin(proposal.apply()).await?;
        let waits = |(address, needs): (&Address, &BTreeMap<Producer, Wait>)| {
            let is_importing = !needs.is_empty() && needs.keys().all(|producer| matches!(producer, Producer::Recorded(_)));
            is_importing || plan.awaiting_restore.contains_key(address)
        };
        let unfinished = (!outcome.withheld().all(waits)).then_some(DeploymentError::unresolved("controller repair operations"));
        DeploymentError::all(outcome.into_errors().chain(unfinished).chain(plan.resolved().err()))
    }

    async fn continuing(&self, state: &Snapshot) -> Result<(BTreeMap<Id<{ Kind::App }>, Uuid>, BTreeSet<Address>), DeploymentError> {
        let (replaced, continuing) = state.running().into_iter().partition::<BTreeMap<_, _>, _>(|(app, _)| state.waiting.contains_key(&app.into()));
        if replaced.is_empty() && state.yielding.is_empty() {
            return Ok((continuing, BTreeSet::new()));
        }
        let reading = async || {
            let grants = self.grants(Some(state)).await;
            Ok::<_, DeploymentError>((grants.waiting(state), grants.ended(state).await?))
        };
        let (waiting, ended) = self.run.bounded(reading).await?;
        let stays = |app: &Address| waiting.contains_key(app) || state.waiting.get(app).is_some_and(|release| release.refused.is_some());
        let former = replaced.into_iter().filter(|(app, _)| stays(&app.into()));
        Ok((continuing.into_iter().chain(former).filter(|(app, _)| !ended.contains(&Address::from(app))).collect(), ended))
    }
}
