use std::collections::BTreeMap;

use futures::future::OptionFuture;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::hosting::Workload;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Producer};
use zirbana_provisioning::graph::Wait;

use super::Applied;
use super::redeployment::RedeploymentError;
use crate::DeploymentError;
use crate::definition::target::Apps;
use crate::errors::refused;
use crate::operator::Operator;
use crate::plan::{Extent, Intended, Purpose, Review, Versions};
use crate::services::postgres::schemas::applied;
use crate::state::release::{Release, ReleaseVersion, Running};
use crate::state::work::workloads::Container;
use crate::state::{Snapshot, environment_address};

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

// --- [REPAIR]

impl Operator<'_> {
    pub async fn repair(&self, revision: Uuid) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        let Some(release) = state.operated().filter(|release| release.revision.id == revision) else { return Ok(()) };
        let is_changing = state.releases.unfinished().any(|(holder, pending)| pending != release || *holder != environment_address());
        if is_changing || state.require_idle(self.name(), None).is_err() {
            return Ok(());
        }
        let (replaced, continuing) = state.running().into_iter().partition::<BTreeMap<_, _>, _>(|(app, _)| state.waiting.contains_key(&app.into()));
        let reading = async || {
            let grants = self.grants(Some(&state)).await;
            Ok::<_, DeploymentError>((grants.waiting(&state), grants.ended(&state).await?))
        };
        let asking = (!(replaced.is_empty() && state.yielding.is_empty())).then(|| Box::pin(self.run.bounded(reading)));
        let (waiting, ended) = OptionFuture::from(asking).await.transpose()?.unwrap_or_default();
        let stays = |app: &Address| waiting.contains_key(app) || state.waiting.get(app).is_some_and(|release| release.refused.is_some());
        let former = replaced.into_iter().filter(|(app, _)| stays(&app.into()));
        let continuing = continuing.into_iter().chain(former).filter(|(app, _)| !ended.contains(&Address::from(app))).collect::<BTreeMap<_, _>>();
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
}
