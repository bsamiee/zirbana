use core::fmt;
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, ResourceOptions, Segment};
use zirbana::resource::queue::Role;
use zirbana_provisioning::graph::Graph;
use zirbana_provisioning::record::Request;
use zirbana_state::records::{Fingerprint, Revision};

use crate::accounts::requirements::Scope;
use crate::disclosure::Kept;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::plan::{Apps, Executable, Proposal, Review};
use crate::release::{Contents, Running, without_apps};
use crate::report::Plan;
use crate::rollout::{Applied, Promotion};
use crate::services::postgres::schemas::applied;
use crate::state::{Snapshot, claimed, environment};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Rollback {
    backend: Name,
    pub(crate) environment: Name,
    release: Option<Revision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    basis: Option<BTreeMap<Address, Fingerprint>>,
    apps: BTreeMap<Name, Restored>,
    #[serde(skip)]
    pub(crate) reviewed: Kept<Option<Box<Executable>>>,
    #[serde(skip)]
    plan: Option<Box<Plan>>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Restored {
    pub from: Option<Uuid>,
    pub to: Option<Uuid>,
}

impl fmt::Display for Rollback {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "Rollback of {}.{}", self.backend, self.environment)?;
        self.release.iter().try_for_each(|release| write!(out, " to release {release}"))?;
        writeln!(out)?;
        self.apps.iter().try_for_each(|(app, Restored { from, to })| match (from, to) {
            (Some(from), Some(to)) if from == to => writeln!(out, "  {app} keeps release {to}"),
            (Some(from), Some(to)) => writeln!(out, "  {app} returns from release {from} to {to}"),
            (None, Some(to)) => writeln!(out, "  {app} returns to release {to}"),
            (_, None) => writeln!(out, "  {app} is removed, as that release did not run it"),
        })?;
        writeln!(out, "Data and the effects of tasks stay as they are. Restoring them is a separate operation.")?;
        self.plan.iter().try_for_each(|plan| write!(out, "{plan}"))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RestoreError {
    #[error("the environment has no applied release")]
    Unapplied,
    #[error("there is no earlier release")]
    NoHistory,
    #[error("release {0} is absent from the history")]
    Unknown(Uuid),
    #[error("{0} ran a task after that release. It may have changed data or produced effects that require recovery")]
    UnresolvedEffects(Box<Address>),
    #[error("{0} had another schema in that release, and a rollback leaves its data in place")]
    Schema(Box<Address>),
    #[error("{0} was renamed or removed after that release, and a rollback creates no empty one in its place")]
    Unrecorded(Box<Address>),
    #[error("the state of {0} changed after the rollback was planned")]
    Changed(Name),
}

impl From<RestoreError> for DeploymentError {
    fn from(error: RestoreError) -> Self { Self::foreign(FailureClass::Refused, error) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn plan(run: &Run, document: &Document, environment: &Name, host: &Host, requested: Option<Uuid>) -> Result<Rollback, DeploymentError> {
    let state = recorded(run, document, environment, host).await?;
    let (release, chosen) = chosen(&state, requested)?;
    let running = state.running();
    let apps = running.keys().chain(chosen.keys()).map(|app| (app.clone(), Restored { from: running.get(app).copied(), to: chosen.get(app).copied() })).collect();
    let selected = selected(&state, release, &apps)?;
    let (restored, contents) = declared(document, environment, &state, (&chosen, &selected))?;
    let mut plan = Proposal::restoring(run, &restored, environment, host, &contents, &selected, Review::Capture).await?.into_report();
    let reviewed = plan.executable.take().map(|Kept(executable)| executable);
    let basis = reviewed.is_none().then(|| state.parts(&zirbana_state::Scope::everything())).transpose()?;
    Ok(Rollback { backend: document.backend.clone(), environment: environment.clone(), release, basis, apps, reviewed: Kept(reviewed), plan: Some(Box::new(plan)) })
}

impl Rollback {
    #[must_use]
    pub fn partial(&self) -> bool { self.plan.as_ref().is_some_and(|plan| plan.partial()) }

    pub async fn restore(self, run: &Run, document: &Document, host: &Host) -> Result<Applied, DeploymentError> {
        let Self { backend, environment, release, basis, apps, reviewed: Kept(reviewed), .. } = self;
        (backend == document.backend).ok_or_else(|| RestoreError::Changed(environment.clone()))?;
        let state = recorded(run, document, &environment, host).await?;
        let selected = reviewed.as_ref().map_or_else(|| selected(&state, release, &apps), |saved| Ok(saved.apps.clone()))?;
        let chosen = apps.iter().filter_map(|(name, app)| Some((name.clone(), app.to?))).collect();
        let (document, contents) = declared(document, &environment, &state, (&chosen, &selected))?;
        let source = release.and_then(|revision| state.history().find(|committed| committed.release.revision == revision)?.release.source);
        let restores = release.map(|release| release.id).or_else(|| apps.values().find(|app| app.from != app.to)?.to);
        let promotion = Some(Promotion { source, restores, expected: None });
        if let Some(saved) = reviewed {
            return saved.resume(run, &document, host, Some(&contents), promotion).await;
        }
        (basis == Some(state.parts(&zirbana_state::Scope::everything())?)).ok_or_else(|| RestoreError::Changed(environment.clone()))?;
        let proposal = Proposal::restoring(run, &document, &environment, host, &contents, &selected, Review::Direct).await?;
        if proposal.report().partial() { Err(DeploymentError::PartialPlan(Box::new(proposal.into_report()))) } else { Box::pin(proposal.apply(run, promotion)).await }
    }
}

pub(crate) fn scope(graph: &Graph<Address, Value>) -> zirbana_state::Scope {
    let changed = graph.changes().flat_map(|change| change.part_of.iter().chain([&change.address])).map(|address| match address.segments() {
        [machine @ Segment::Machine(_), Segment::Runtime] => machine.clone().into(),
        _ => claimed(address),
    });
    zirbana_state::Scope::write(changed.chain([environment()])).reading(graph.iter().map(|change| &change.address))
}

async fn recorded(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<Snapshot, DeploymentError> {
    let operator = Operator::open(run, document, Some(crate::plan::environment(document, environment)?), host, Scope::Access).await?;
    run.bounded(async || operator.state().await).await
}

// --- [SELECTION]

fn chosen(state: &Snapshot, requested: Option<Uuid>) -> Result<(Option<Revision>, BTreeMap<Name, Uuid>), RestoreError> {
    let current = state.history().next().ok_or(RestoreError::Unapplied)?;
    let committed = match requested.or_else(|| state.pending()?.restores) {
        None if state.pending().is_some() => current,
        None => state.earlier().ok_or(RestoreError::NoHistory)?,
        Some(wanted) => match state.history().find(|committed| committed.release.revision.id == wanted) {
            Some(committed) => committed,
            None => {
                let (app, _) = requests(state).find(|(_, request)| request.id == wanted).ok_or(RestoreError::Unknown(wanted))?;
                return Ok((None, state.running().into_iter().chain([(app.clone(), wanted)]).collect()));
            }
        },
    };
    Ok((Some(committed.release.revision), committed.apps))
}

fn selected(state: &Snapshot, release: Option<Revision>, apps: &BTreeMap<Name, Restored>) -> Result<Apps, DeploymentError> {
    let is_open = |app: &Name| state.record(&Address::from(Segment::App(app.clone())).child(Segment::Release)).is_some_and(|record| record.open().is_some());
    let moved = apps.iter().filter(|(app, Restored { from, to })| from != to || release.is_some() && is_open(app));
    let moved = moved.map(|(app, Restored { to, .. })| to.map(|_| Id::try_from(app.clone())).transpose()).collect::<Result<Option<Apps>, _>>()?;
    Ok(moved.unwrap_or_default())
}

fn requests(state: &Snapshot) -> impl Iterator<Item = (&Name, &Request<Address>)> {
    let standing = state.records.iter().filter_map(|(address, record)| Some((address, record.standing.as_ref()?)));
    standing.chain(state.released()).filter_map(|(address, request)| if let [Segment::App(app)] | [Segment::App(app), Segment::Release] = address.segments() { Some((app, request)) } else { None })
}

// --- [DEFINITION]

fn declared(document: &Document, environment: &Name, state: &Snapshot, (chosen, selected): (&BTreeMap<Name, Uuid>, &Apps)) -> Result<(Document, BTreeMap<Name, (Contents, Running)>), DeploymentError> {
    let is_held = |address: &Address| state.record(address).is_some_and(|record| record.standing.is_some());
    let is_covered = |app: &Name| selected.is_empty() || selected.iter().any(|moved| moved.name() == app);
    let held = chosen.iter().map(|(app, id)| {
        let (_, request) = requests(state).find(|(held, request)| *held == app && request.id == *id).ok_or(RestoreError::Unknown(*id))?;
        let (contents, running) = (Contents::read(request)?, Running::read(request)?.ok_or(RestoreError::Unknown(*id))?);
        let ran_since = state.runs_of(app).into_iter().find(|(task, run)| is_covered(app) && running.last_runs.get(task) != Some(run));
        ran_since.map_or(Ok(()), |(task, _)| Err(RestoreError::UnresolvedEffects(Box::new(task))))?;
        let databases = contents.app.resources.keys().filter(|_| is_covered(app)).filter_map(|key| contents.app.address(key));
        let earlier = |owner: &Address| contents.schemas.iter().find(|schema| schema.owner == *owner).map(|schema| schema.digest.as_str());
        let changed = databases.filter(|address| address.kind() == Kind::Database && is_held(address)).find(|owner| earlier(owner) != applied(state, owner));
        changed.map_or(Ok(()), |owner| Err(RestoreError::Schema(Box::new(owner))))?;
        Ok((app.clone(), (contents, running)))
    });
    let held = held.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
    let mut restored = document.clone();
    restored.apps.retain(|app| !held.contains_key(app.id.name()));
    restored.apps.extend(held.values().map(|(contents, _)| contents.app.clone()));
    let named = restored.environments.iter_mut().find(|declared| declared.id.name() == environment).ok_or_else(|| RestoreError::Changed(environment.clone()))?;
    *named = without_apps(named);
    let apps = held.keys().map(|app| Id::try_from(app.clone())).collect::<Result<_, _>>()?;
    named.apps = Some(NEVec::try_from_vec(apps).ok_or(RestoreError::NoHistory)?.into());
    for (Contents { place, overrides, routes, .. }, _) in held.values() {
        named.place.extend_from_slice(place);
        named.overrides.extend_from_slice(overrides);
        named.routes.extend_from_slice(routes);
    }
    let mut project = restored.compile()?.into_document();
    let requested = project.apps.iter().filter(|app| held.contains_key(app.id.name())).flat_map(|app| app.resources.iter().map(|(key, request)| (request, request.address(&app.id, key))));
    let mut stored = requested.filter(|(request, address)| address.kind() != Kind::Cache && request.options().is_some() && request.queue_role() != Some(Role::Sender));
    let unrecorded = stored.find(|(_, address)| !is_held(address));
    unrecorded.map_or(Ok(()), |(_, address)| Err(RestoreError::Unrecorded(Box::new(address))))?;
    project.apps = project.apps.iter().map(|app| governed(app, document, state)).collect();
    Ok((project, held))
}

fn governed(app: &App, document: &Document, state: &Snapshot) -> App {
    let current = document.app(app.id.name());
    let recorded = |address: &Address| ResourceOptions { protect: state.record(address).and_then(|record| record.standing.as_ref()).is_some_and(|request| request.protected), .. };
    let options = current.map_or_else(|| recorded(&Address::from(&app.id).child(Segment::Release)), |held| held.options.clone());
    let resources = app.resources.iter().map(|(key, request)| {
        let stated = current.and_then(|held| held.resources.get(key)?.options().cloned());
        (key.clone(), request.clone().managed(stated.unwrap_or_else(|| recorded(&request.address(&app.id, key)))))
    });
    App { resources: resources.collect(), options, ..app.clone() }
}
