use core::fmt;
use core::future::ready;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use futures::future::join_all;
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use oci_spec::image::Platform;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::app::App;
use zirbana::environment::Environment;
use zirbana::names::{Key, Name};
use zirbana::overrides::Binding;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, ResourceOptions, Segment};
use zirbana::resource::queue::Role;
use zirbana::values::View;
use zirbana_docker::Docker;
use zirbana_provisioning::record::Request;
use zirbana_state::records::{Fingerprint, Revision};

use crate::application::image::Builds;
use crate::definition::disclosure::Kept;
use crate::definition::target::Apps;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::plan::report::Plan;
use crate::plan::{Executable, Proposal, Review};
use crate::releases::{Applied, Promotion};
use crate::services::postgres::schemas::applied;
use crate::state::release::{Contents, Release, without_apps};
use crate::state::{Snapshot, covers, environment_address};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Restored {
    pub from: Option<Uuid>,
    pub to: Option<Uuid>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Rollback {
    backend: Name,
    pub(crate) environment: Name,
    release: Option<Revision>,
    basis: Fingerprint,
    moves: BTreeMap<Address, Address>,
    apps: BTreeMap<Name, Restored>,
    selected: Apps,
    #[serde(skip)]
    pub(crate) reviewed: Kept<Option<Box<Executable>>>,
    #[serde(skip)]
    plan: Option<Box<Plan>>,
}

impl Rollback {
    #[must_use]
    pub const fn apps(&self) -> &BTreeMap<Name, Restored> { &self.apps }

    #[must_use]
    pub fn is_partial(&self) -> bool { self.plan.as_ref().is_some_and(|plan| plan.is_partial()) }

    fn promotion(&self, state: &Snapshot, chosen: &BTreeMap<Name, Uuid>) -> Result<Promotion, RestoreError> {
        let changed = || RestoreError::Changed(self.environment.clone());
        let saved = self.reviewed.0.as_deref();
        saved.is_none_or(|plan| (&plan.environment, &plan.apps) == (&self.environment, &self.selected)).ok_or_else(changed)?;
        let resumed = saved.and_then(|plan| state.release(plan.revision));
        let (target, source) = match self.release {
            None => {
                let app = self.selected.iter().exactly_one().map_err(|_| changed())?;
                (*chosen.get(app.name()).ok_or_else(changed)?, None)
            }
            Some(revision) => match state.history().find(|held| held.release.revision == revision) {
                Some(held) => {
                    let matches = |app: &Id<{ Kind::App }>| chosen.get(app.name()).is_some_and(|id| held.apps.get(app.name()) == Some(id));
                    (self.selected.iter().all(matches) && (!self.selected.is_empty() || held.apps == *chosen)).ok_or_else(changed)?;
                    (revision.id, held.release.source)
                }
                None => {
                    let held = resumed.filter(|_| state.deployment(revision.id).is_none()).ok_or(RestoreError::Unknown(revision.id))?;
                    (revision.id, held.source)
                }
            },
        };
        resumed.is_none_or(|held| held.restores == Some(target)).ok_or_else(changed)?;
        Ok(Promotion { source, restores: Some(target), expected: saved.is_none().then_some(self.basis), .. })
    }

    pub async fn restore(self, run: &Run, document: &Document, host: &Host) -> Result<Applied, DeploymentError> {
        let changed = || RestoreError::Changed(self.environment.clone());
        (self.backend == document.backend).ok_or_else(changed)?;
        let state = recorded(run, document, &self.environment, host).await?;
        (self.reviewed.0.is_some() || self.basis == state.fingerprint()? && state.unreviewed_move(&self.moves).is_none()).ok_or_else(changed)?;
        let chosen = self.apps.iter().filter_map(|(name, app)| Some((name.clone(), app.to?))).collect();
        let promotion = Some(self.promotion(&state, &chosen)?);
        let Self { environment, selected, reviewed: Kept(reviewed), .. } = self;
        let (document, contents) = declared(document, &environment, &state, &chosen, Some(&selected))?;
        if let Some(saved) = reviewed {
            return saved.resume(run, &document, host, Some(&contents), promotion).await;
        }
        let proposal = Proposal::restoring(run, &document, &environment, host, &contents, &selected, Review::Direct).await?;
        Box::pin(proposal.apply_resolved(run, promotion)).await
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

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Resumed {
    pub environment: Name,
    pub rollback: Option<Uuid>,
}

impl fmt::Display for Resumed {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "Delivery for {} can promote again", self.environment)?;
        self.rollback.iter().try_for_each(|rollback| write!(out, " after rollback {rollback}"))?;
        writeln!(out)
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RestoreError {
    #[error("the environment has no applied release")]
    Unapplied,
    #[error("there is no earlier release")]
    NoHistory,
    #[error("the state holds no release {0}. An `apply` forgets a release once no machine and no registry has its image")]
    Unknown(Uuid),
    #[error("{0} ran a task after that release. It may have changed data or produced effects that require recovery")]
    UnresolvedEffects(Box<Address>),
    #[error("{0} had another schema in that release, and a rollback leaves its data in place")]
    Schema(Box<Address>),
    #[error("{0} was renamed or removed after that release, and a rollback creates no empty one in its place")]
    Unrecorded(Box<Address>),
    #[error("the state of {0} changed after the rollback was planned")]
    Changed(Name),
    #[error("rollback {rollback} holds delivery for {environment}. Run `release resume {environment}` to allow the next promotion")]
    Held { environment: Name, rollback: Uuid },
}

impl From<RestoreError> for DeploymentError {
    fn from(error: RestoreError) -> Self { Self::foreign(FailureClass::Refused, error) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn resume(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<Resumed, DeploymentError> {
    let operator = Operator::connecting(run, document, Some(crate::definition::target::environment(document, environment)?), host);
    let scope = zirbana_state::Scope::write([environment_address()]);
    let rollback = operator.claimed(run, scope, format_args!("release resume {environment}"), async |claim| claim.update(|state| Ok::<_, DeploymentError>(state.rollback_hold.take())).await).await?;
    Ok(Resumed { environment: environment.clone(), rollback })
}

pub(crate) async fn require_delivery(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    permitted(&recorded(run, document, environment, host).await?, environment)
}

pub(crate) fn permitted(state: &Snapshot, environment: &Name) -> Result<(), DeploymentError> {
    state.rollback_hold.map_or(Ok(()), |rollback| Err(RestoreError::Held { environment: environment.clone(), rollback }.into()))
}

pub async fn plan(run: &Run, document: &Document, environment: &Name, host: &Host, requested: Option<Uuid>) -> Result<Rollback, DeploymentError> {
    let state = recorded(run, document, environment, host).await?;
    let (release, chosen, covered) = chosen(&state, requested)?;
    let running = state.running();
    let apps = running.keys().chain(chosen.keys()).unique().map(|app| (app.clone(), Restored { from: running.get(app).copied(), to: chosen.get(app).copied() })).collect();
    let selected = selected(&state, release, &apps, &covered)?;
    let (restored, contents) = declared(document, environment, &state, &chosen, Some(&selected))?;
    let mut plan = Proposal::restoring(run, &restored, environment, host, &contents, &selected, Review::Capture).await?.into_report();
    let reviewed = plan.executable.take().map(|Kept(executable)| executable);
    Ok(Rollback {
        backend: document.backend.clone(),
        environment: environment.clone(),
        release,
        basis: state.fingerprint()?,
        moves: state.moving,
        apps,
        selected,
        reviewed: Kept(reviewed),
        plan: Some(Box::new(plan)),
    })
}

async fn recorded(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<Snapshot, DeploymentError> {
    let operator = Operator::connecting(run, document, Some(crate::definition::target::environment(document, environment)?), host);
    run.bounded(async || operator.state().await).await
}

// --- [REPAIR]

pub(crate) fn pin_containers(state: &Snapshot, named: &mut Environment) -> Result<(), DeploymentError> {
    let mut pinned = named.containers.iter_mut().filter_map(|container| {
        let held = state.record(&Address::from(&container.id))?.current.as_ref()?;
        Some((&mut container.image, held.work.get("image")?.as_str()?))
    });
    pinned.try_for_each(|(image, reference)| {
        *image = reference.parse()?;
        Ok(())
    })
}

pub(crate) async fn reconcile(run: &Run, document: &Document, environment: &Name, host: &Host, revision: Uuid) -> Result<(), DeploymentError> {
    let state = recorded(run, document, environment, host).await?;
    let Some(release) = state.whole_release().filter(|release| state.is_operated() && release.revision.id == revision) else { return Ok(()) };
    if state.pending().is_some_and(|pending| pending != release || !state.holders().eq([&environment_address()])) {
        return Ok(());
    }
    if crate::rotation::ensure_idle(&state, environment).is_err() || !crate::continuity::recovery::affected(&state)?.is_empty() {
        return Ok(());
    }
    let current = crate::definition::target::environment(document, environment)?;
    let (mut retained, contents) = match state.running() {
        running if !running.is_empty() => declared(document, environment, &state, &running, None)?,
        _ if document.apps.iter().any(|app| current.runs(&app.id)) => return Ok(()),
        _ => (document.clone(), BTreeMap::new()),
    };
    let named = retained.environments.iter_mut().find(|named| named.id.name() == environment).ok_or_else(|| RestoreError::Changed(environment.clone()))?;
    pin_containers(&state, named)?;
    let proposal = Proposal::restoring(run, &retained, environment, host, &contents, &Apps::new(), Review::Repair(release.revision)).await?;
    let Applied { plan, outcome } = Box::pin(proposal.repair(run, state.fingerprint()?)).await?;
    let unfinished = outcome.withheld.keys().any(|address| !plan.awaiting_restore.contains_key(address)).then_some(DeploymentError::Unresolved("controller repair operations"));
    DeploymentError::all(outcome.failures.into_iter().chain(unfinished).chain(plan.resolved().err()))
}

// --- [SELECTION]

fn chosen(state: &Snapshot, requested: Option<Uuid>) -> Result<(Option<Revision>, BTreeMap<Name, Uuid>, BTreeSet<Address>), RestoreError> {
    state.applied().ok_or(RestoreError::Unapplied)?;
    let whole = || BTreeSet::from([environment_address()]);
    let Some((wanted, covered)) = requested.map(|wanted| (wanted, whole())).or_else(|| state.returning()) else {
        let committed = if state.pending().is_some() { state.history().next() } else { state.earlier() }.ok_or(RestoreError::NoHistory)?;
        return Ok((Some(committed.release.revision), committed.apps, whole()));
    };
    let (release, returned, covered) = match state.history().find(|committed| committed.release.revision.id == wanted) {
        Some(committed) => (Some(committed.release.revision), committed.apps, covered),
        None => {
            let (app, _) = requests(state).find(|(_, request)| request.id == wanted).ok_or(RestoreError::Unknown(wanted))?;
            (None, BTreeMap::from([(app.clone(), wanted)]), BTreeSet::from([Segment::App(app.clone()).into()]))
        }
    };
    let is_covered = |app: &Name| covers(&covered, &Segment::App(app.clone()).into());
    let beside = state.running().into_iter().filter(|(app, _)| !is_covered(app));
    let apps = beside.chain(returned.into_iter().filter(|(app, _)| is_covered(app))).collect();
    Ok((release, apps, covered))
}

fn selected(state: &Snapshot, release: Option<Revision>, apps: &BTreeMap<Name, Restored>, covered: &BTreeSet<Address>) -> Result<Apps, DeploymentError> {
    let unfinished = state.holders().filter(|holder| covers(covered, holder)).map(|holder| holder.root().try_as_app_ref());
    let Some(pending) = unfinished.collect::<Option<BTreeSet<_>>>() else { return Ok(Apps::new()) };
    let targeted = |app: &Name| {
        let address = Address::from(Segment::App(app.clone())).child(Segment::Release);
        covers(covered, &address) && (release.is_none() || state.record(&address).is_some_and(|record| record.open().is_some()))
    };
    let moved = apps.iter().filter_map(|(app, Restored { from, to })| (from != to || targeted(app)).then_some(app));
    let retained = moved.chain(pending).map(|app| apps.get(app)?.to.map(|_| app)).collect::<Option<BTreeSet<_>>>();
    Ok(retained.unwrap_or_default().into_iter().cloned().map(Id::try_from).collect::<Result<_, _>>()?)
}

fn requests(state: &Snapshot) -> impl Iterator<Item = (&Name, &Request<Address>)> {
    let standing = state.apps().filter_map(|(app, record)| Some((app, record.current.as_ref()?)));
    standing.chain(state.released().filter_map(|(app, request)| Some((app.root().try_as_app_ref()?, request))))
}

// --- [RETENTION]

pub(crate) async fn needed(state: &Snapshot, builds: &Builds<'_>, engines: &BTreeMap<&Name, Option<(Docker, &Platform)>>, bound: NonZero<usize>) -> Result<BTreeSet<Uuid>, DeploymentError> {
    let released = state
        .released()
        .filter_map(|(_, request)| {
            Release::read(request).transpose().map(|release| {
                let release = release?;
                let images = release.running.images.iter().map(|(machine, digest)| Either::Left((machine.clone(), digest.clone())));
                Ok::<_, DeploymentError>((images.chain(release.published().map(Either::Right)).collect::<Vec<_>>(), request.id))
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let asking = stream::iter(released.iter().flat_map(|(images, _)| images).unique()).map(async |place| {
        let is_held = match place {
            Either::Left((machine, digest)) => match engines.get(machine) {
                Some(Some((docker, platform))) => !matches!(docker.image(digest.as_ref(), Some(platform)).await, Ok(None)),
                Some(None) => true,
                None => state.hosts.contains_key(machine),
            },
            Either::Right(reference) => !matches!(builds.registry.find(reference).await, Ok(None)),
        };
        is_held.then_some(place)
    });
    let held = asking.buffer_unordered(bound.get()).filter_map(ready).collect::<HashSet<_>>().await;
    let imaged = released.iter().filter(|(images, _)| images.iter().any(|place| held.contains(place))).map(|(_, id)| *id);
    Ok(imaged.chain(state.releasing().map(|request| request.id)).collect())
}

// --- [DEFINITION]

pub(crate) fn declared(
    document: &Document,
    environment: &Name,
    state: &Snapshot,
    chosen: &BTreeMap<Name, Uuid>,
    rollback: Option<&Apps>,
) -> Result<(Document, BTreeMap<Name, Release>), DeploymentError> {
    let is_held = |address: &Address| state.record(address).is_some_and(|record| record.current.is_some());
    let retained = requests(state).filter(|(name, request)| chosen.get(*name) == Some(&request.id)).collect::<BTreeMap<_, _>>();
    let held = chosen.iter().map(|(app, id)| {
        let request = retained.get(app).ok_or(RestoreError::Unknown(*id))?;
        let release = Release::read(request)?.ok_or(RestoreError::Unknown(*id))?;
        if rollback.is_some_and(|selected| selected.is_empty() || selected.contains(app)) {
            let ran_since = state.runs_of(app).into_iter().find(|(task, run)| release.running.last_runs.get(task) != Some(run));
            ran_since.map_or(Ok(()), |(task, _)| Err(RestoreError::UnresolvedEffects(Box::new(task))))?;
            let contents = &release.contents;
            let databases = contents.app.resources.keys().filter_map(|key| contents.app.address(key));
            let earlier = |owner: &Address| contents.schemas.iter().find(|schema| schema.owner == *owner).map(|schema| schema.digest.as_str());
            let changed = databases.filter(|database| database.kind() == Kind::Database && is_held(database)).find(|owner| earlier(owner) != applied(state, owner));
            changed.map_or(Ok(()), |owner| Err(RestoreError::Schema(Box::new(owner))))?;
        }
        Ok((app.clone(), release))
    });
    let held = held.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
    let apps = held.keys().map(|app| Id::try_from(app.clone())).collect::<Result<_, _>>()?;
    compose(document, environment, state, held, Some(apps))
}

async fn reusable(operator: &Operator<'_>, named: &Environment, state: &Snapshot, apps: &Apps) -> Result<BTreeMap<Name, Release>, DeploymentError> {
    let connections = operator.connections(named);
    let requests = apps.iter().filter_map(|id| state.record(&Address::from(id).child(Segment::Release))?.current.as_ref());
    let releases = requests.map(|request| Release::read(request)?.ok_or_else(|| RestoreError::Unknown(request.id).into())).collect::<Result<Vec<_>, DeploymentError>>()?;
    let reading = releases.into_iter().map(async |release| {
        let looking = release.running.images.iter().map(async |(on, digest)| {
            let Some(machine) = named.machines.iter().find(|machine| machine.id.name() == on) else { return false };
            let looked = async { Ok::<_, DeploymentError>(connections.docker(machine, state).await?.image(digest.as_ref(), None).await?) };
            !matches!(looked.await, Ok(None))
        });
        let on_machines = join_all(looking).await;
        let is_available = release.published().next().is_some() || !on_machines.is_empty() && on_machines.into_iter().all(|holds_image| holds_image);
        is_available.then(|| (release.contents.app.id.name().clone(), release))
    });
    Ok(join_all(reading).await.into_iter().flatten().collect())
}

pub(crate) async fn recovery(run: &Run, document: &Document, named: &Environment, host: &Host, state: &Snapshot, apps: &Apps) -> Result<(Document, BTreeMap<Name, Release>), DeploymentError> {
    let operator = Operator::connecting(run, document, Some(named), host);
    let releases = run.bounded(async || reusable(&operator, named, state, apps).await).await?;
    if releases.is_empty() { Ok((document.clone(), releases)) } else { compose(document, named.id.name(), state, releases, None) }
}

fn compose(
    document: &Document,
    environment: &Name,
    state: &Snapshot,
    held: BTreeMap<Name, Release>,
    apps: Option<Vec<Id<{ Kind::App }>>>,
) -> Result<(Document, BTreeMap<Name, Release>), DeploymentError> {
    let mut restored = document.clone();
    restored.apps.retain(|app| !held.contains_key(app.id.name()));
    restored.apps.extend(held.values().map(|release| release.contents.app.clone()));
    let named = restored.environments.iter_mut().find(|declared| declared.id.name() == environment).ok_or_else(|| RestoreError::Changed(environment.clone()))?;
    let remaining = without_apps(named, |app| apps.is_some() || held.contains_key(app));
    *named = Environment { apps: apps.or_else(|| named.apps.take()), ..remaining };
    for Release { contents: Contents { place, overrides, routes, .. }, .. } in held.values() {
        named.place.extend_from_slice(place);
        named.overrides.extend_from_slice(overrides);
        named.routes.extend_from_slice(routes);
    }
    let mut project = restored.compile()?.into_document();
    let view = View { document: &project, environment: project.environment(environment) };
    let is_foreign = |app: &App, key: &Key| matches!(view.binding(app, key), Some((_, Binding::Granted(_) | Binding::Endpoint(_))));
    let requested = project.apps.iter().filter(|app| held.contains_key(app.id.name()));
    let requested = requested.flat_map(|app| app.resources.iter().filter(|(key, _)| !is_foreign(app, key)).map(|(key, request)| (request, request.address(&app.id, key))));
    let mut stored = requested.filter(|(request, address)| address.kind() != Kind::Cache && request.options().is_some() && request.queue_role() != Some(Role::Sender));
    let unrecorded = stored.find(|(_, address)| state.record(address).is_none_or(|record| record.current.is_none()));
    unrecorded.map_or(Ok(()), |(_, address)| Err(RestoreError::Unrecorded(Box::new(address))))?;
    project.apps = project.apps.iter().map(|app| governed(app, document, state)).collect();
    Ok((project, held))
}

fn governed(app: &App, document: &Document, state: &Snapshot) -> App {
    let current = document.app(app.id.name());
    let recorded = |address: &Address| ResourceOptions { protect: state.record(address).and_then(|record| record.current.as_ref()).is_some_and(|request| request.protected), .. };
    let options = current.map_or_else(|| recorded(&Address::from(&app.id).child(Segment::Release)), |held| held.options.clone());
    let resources = app.resources.iter().map(|(key, request)| {
        let stated = current.and_then(|held| held.resources.get(key)?.options().cloned());
        (key.clone(), request.clone().managed(stated.unwrap_or_else(|| recorded(&request.address(&app.id, key)))))
    });
    App { resources: resources.collect(), options, ..app.clone() }
}
