use core::fmt;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::names::Name;
use zirbana::project::{Document, Project};
use zirbana::reference::{Address, Id, Kind, ResourceOptions, Segment};
use zirbana::resource::queue::Role;
use zirbana_provisioning::record::Request;
use zirbana_state::records::{Fingerprint, Revision};

use crate::DeploymentError;
use crate::accounts::requirements::Scope;
use crate::application::task::{Attempt, Purpose};
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::plan::{Apps, Proposal};
use crate::release::{Contents, Running, without_apps};
use crate::report::Plan;
use crate::rollout::{Applied, Promotion};
use crate::state::{Committed, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Rollback {
    backend: Name,
    pub(crate) environment: Name,
    release: Option<Revision>,
    basis: BTreeMap<Address, Fingerprint>,
    apps: BTreeMap<Name, Restored>,
    #[serde(skip)]
    plan: Option<Box<Plan>>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Restored {
    pub from: Option<Uuid>,
    pub to: Option<Uuid>,
}

impl Rollback {
    #[must_use]
    pub const fn apps(&self) -> &BTreeMap<Name, Restored> { &self.apps }

    #[must_use]
    pub fn partial(&self) -> bool { self.plan.as_ref().is_some_and(|plan| plan.partial()) }

    pub async fn restore(self, run: &Run, document: &Document, host: &Host) -> Result<Applied, DeploymentError> {
        let state = run.bounded(async || recorded(run, document, &self.environment, host).await).await?;
        let changed = || RestoreError::Changed(self.environment.clone());
        let is_based = |basis: &BTreeMap<Address, Fingerprint>| basis.iter().all(|(address, held)| self.basis.get(address).is_none_or(|planned| planned == held));
        let selected = selected(&state, self.release, &self.apps)?;
        (self.backend == document.backend && state.parts(&scope(&selected))? == self.basis).ok_or_else(changed)?;
        let chosen = self.apps.iter().filter_map(|(name, app)| Some((name.clone(), app.to?))).collect();
        let (document, contents) = declared(document, &self.environment, &state, &chosen)?;
        let source = self.release.and_then(|revision| state.history().find(|committed| committed.release.revision == revision)?.release.source);
        let proposal = Proposal::restoring(run, &document, &self.environment, host, (&contents, &selected)).await?;
        proposal.basis().is_none_or(is_based).ok_or_else(changed)?;
        if proposal.report().partial() {
            Err(DeploymentError::PartialPlan(Box::new(proposal.into_report())))
        } else {
            Box::pin(proposal.apply(run, Some(Promotion { source, expected: None }))).await
        }
    }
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
    fn from(error: RestoreError) -> Self { Self::Rollback(Box::new(error)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn plan(run: &Run, document: &Document, environment: &Name, host: &Host, requested: Option<Uuid>) -> Result<Rollback, DeploymentError> {
    let state = run.bounded(async || recorded(run, document, environment, host).await).await?;
    let (release, chosen) = chosen(&state, requested)?;
    let (restored, contents) = declared(document, environment, &state, &chosen)?;
    let standing = state.records.iter().filter_map(|(address, record)| if let [Segment::App(app), Segment::Release] = address.segments() { Some((app.clone(), record.basis()?)) } else { None });
    let standing = standing.collect::<BTreeMap<_, _>>();
    let apps = standing.keys().chain(chosen.keys()).map(|app| (app.clone(), Restored { from: standing.get(app).copied(), to: chosen.get(app).copied() })).collect();
    let selected = selected(&state, release, &apps)?;
    let proposal = Proposal::restoring(run, &restored, environment, host, (&contents, &selected)).await?;
    let moved = contents.iter().map(|(app, (earlier, _))| (Address::from(Segment::App(app.clone())), earlier)).filter(|(id, _)| scope(&selected).writes(id));
    let changed = moved.into_iter().find_map(|(id, earlier)| {
        let current = proposal.report().schemas().iter().filter(|schema| id.contains(&schema.owner)).collect::<Vec<_>>();
        earlier.schemas.iter().find(|schema| !current.contains(schema)).or_else(|| current.into_iter().find(|schema| !earlier.schemas.contains(schema))).map(|schema| schema.owner.clone())
    });
    changed.map_or(Ok(()), |owner| Err(RestoreError::Schema(Box::new(owner))))?;
    Ok(Rollback { backend: document.backend.clone(), environment: environment.clone(), release, basis: state.parts(&scope(&selected))?, apps, plan: Some(Box::new(proposal.into_report())) })
}

async fn recorded(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<Snapshot, DeploymentError> {
    Operator::open(run, document, Some(crate::plan::environment(document, environment)?), host, Scope::Access).await?.state().await
}

fn chosen(state: &Snapshot, requested: Option<Uuid>) -> Result<(Option<Revision>, BTreeMap<Name, Uuid>), RestoreError> {
    let current = state.history().next().ok_or(RestoreError::Unapplied)?;
    let committed = match requested {
        Some(wanted) => state.history().find(|committed| committed.release.revision.id == wanted),
        None if state.pending().is_some() => Some(current),
        None => Some(state.history().find(|earlier| earlier.apps != current.apps).ok_or(RestoreError::NoHistory)?),
    };
    match (committed, requested) {
        (Some(Committed { release, apps, .. }), _) => Ok((Some(release.revision), apps)),
        (None, wanted) => {
            let wanted = wanted.ok_or(RestoreError::NoHistory)?;
            let (app, _) = requests(state).find(|(_, request)| request.id == wanted).ok_or(RestoreError::Unknown(wanted))?;
            let standing =
                state.records.iter().filter_map(|(address, record)| if let [Segment::App(name), Segment::Release] = address.segments() { Some((name.clone(), record.basis()?)) } else { None });
            Ok((None, standing.chain([(app.clone(), wanted)]).collect()))
        }
    }
}

fn selected(state: &Snapshot, release: Option<Revision>, apps: &BTreeMap<Name, Restored>) -> Result<Apps, DeploymentError> {
    let is_open = |app: &Name| state.record(&Address::from(Segment::App(app.clone())).child(Segment::Release)).is_some_and(|record| record.open().is_some());
    let moved = apps.iter().filter(|(app, Restored { from, to })| from != to || release.is_some() && is_open(app)).collect::<Vec<_>>();
    if moved.iter().any(|(_, app)| app.to.is_none()) {
        return Ok(Apps::new());
    }
    Ok(moved.into_iter().map(|(app, _)| Id::try_from(app.clone())).collect::<Result<_, _>>()?)
}

fn scope(selected: &Apps) -> zirbana_state::Scope { if selected.is_empty() { zirbana_state::Scope::everything() } else { zirbana_state::Scope::write(selected) } }

fn requests(state: &Snapshot) -> impl Iterator<Item = (&Name, &Request<Address>)> {
    let standing = state.records.iter().filter_map(|(address, record)| if let [Segment::App(app), Segment::Release] = address.segments() { Some((app, record.standing.as_ref()?)) } else { None });
    standing.chain(state.released().filter_map(|(address, request)| if let [Segment::App(app)] = address.segments() { Some((app, request)) } else { None }))
}

fn declared(document: &Document, environment: &Name, state: &Snapshot, chosen: &BTreeMap<Name, Uuid>) -> Result<(Document, BTreeMap<Name, (Contents, Running)>), DeploymentError> {
    let held = requests(state).filter(|(app, request)| chosen.get(*app) == Some(&request.id)).map(|(app, request)| {
        let contents = Contents::read(request).zip(Running::read(request)?).ok_or(RestoreError::Unknown(request.id))?;
        let ran_since = |(address, record): (&Address, &zirbana_provisioning::record::Record<Address>)| {
            let attempt = Attempt::latest(record).filter(|attempt| attempt.container.is_some())?;
            let ran = record.latest.as_ref().or(record.standing.as_ref())?;
            (matches!(address.segments(), [Segment::App(held), Segment::Process(_)] if held == app)
                && ran.at > request.at
                && matches!(attempt.purpose, Purpose::Release(identity) if identity != contents.0.identity))
            .then(|| address.clone())
        };
        state.records.iter().find_map(ran_since).map_or(Ok(()), |address| Err(RestoreError::UnresolvedEffects(Box::new(address))))?;
        Ok((app.clone(), contents))
    });
    let held = held.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
    if let Some((_, &lost)) = chosen.iter().find(|(app, _)| !held.contains_key(*app)) {
        return Err(RestoreError::Unknown(lost).into());
    }
    let mut restored = document.clone();
    restored.apps.retain(|app| !held.contains_key(app.id.name()));
    let named = restored.environments.iter_mut().find(|declared| declared.id.name() == environment).ok_or_else(|| RestoreError::Changed(environment.clone()))?;
    let id = serde_json::to_value(&named.id)?;
    *named = without_apps(named);
    let mut value = serde_json::to_value(&restored)?;
    let rows = |within: &mut Value, key: &str, added: Vec<Value>| {
        let rows = within.as_object_mut().map(|fields| fields.entry(key).or_insert_with(|| Value::Array(Vec::new())));
        rows.and_then(Value::as_array_mut).into_iter().for_each(|rows| rows.extend(added.iter().cloned()));
    };
    rows(&mut value, "apps", held.values().map(|(contents, _)| contents.app.clone()).collect());
    let environments = value.get_mut("environments").and_then(Value::as_array_mut).into_iter().flatten();
    for declared in environments.filter(|declared| declared.get("id") == Some(&id)) {
        let running = held.keys().map(|app| Ok(serde_json::to_value(Id::<{ Kind::App }>::try_from(app.clone())?)?)).collect::<Result<_, DeploymentError>>()?;
        rows(declared, "apps", running);
        held.values().flat_map(|(contents, _)| &contents.rules).for_each(|(key, rules)| rows(declared, key, rules.clone()));
    }
    let mut project = Project::from_json(&serde_json::to_vec(&value)?)?.into_document();
    let requested = project.apps.iter().filter(|app| held.contains_key(app.id.name())).flat_map(|app| app.resources.iter().map(|(key, request)| (request, request.address(&app.id, key))));
    let mut stored = requested.filter(|(request, address)| address.kind() != Kind::Cache && request.options().is_some() && request.queue_role() != Some(Role::Sender));
    let unrecorded = stored.find(|(_, address)| state.record(address).is_none_or(|record| record.standing.is_none()));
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
