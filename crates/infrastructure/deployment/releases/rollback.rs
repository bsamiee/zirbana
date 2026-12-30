use core::fmt;
use core::future::ready;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use oci_spec::image::Platform;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::app::App;
use zirbana::environment::Environment;
use zirbana::hosting::{Place, Replicas, Workload};
use zirbana::names::{Key, Name};
use zirbana::overrides::Binding;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, ProcessReference, Producer, ResourceOptions, Segment};
use zirbana::resource::queue::Role;
use zirbana::values::View;
use zirbana_docker::Docker;
use zirbana_provisioning::graph::Wait;
use zirbana_provisioning::record::Request;
use zirbana_state::records::{Fingerprint, Revision};

use crate::application::image::Builds;
use crate::definition::disclosure::Kept;
use crate::definition::target::Apps;
use crate::errors::Recovery;
use crate::grants::Grants;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::plan::report::Plan;
use crate::plan::{Executable, Intended, Proposal, Review};
use crate::releases::{Applied, Promotion};
use crate::services::postgres::schemas::applied;
use crate::state::release::{Contents, Release, ReleaseVersion, Running, WaitingVersion, without_apps};
use crate::state::retention::OpenJobs;
use crate::state::work::workloads::Container;
use crate::state::work::{Infrastructure, Resource};
use crate::state::{Snapshot, covers, environment_address};
use crate::{DeploymentError, FailureClass, SuggestedCall};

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
    apps: BTreeMap<Id<{ Kind::App }>, Restored>,
    selected: Apps,
    #[serde(skip)]
    pub(crate) reviewed: Kept<Option<Box<Executable>>>,
    #[serde(skip)]
    plan: Option<Box<Plan>>,
}

impl Rollback {
    #[must_use]
    pub const fn apps(&self) -> &BTreeMap<Id<{ Kind::App }>, Restored> { &self.apps }

    #[must_use]
    pub fn is_partial(&self) -> bool { self.plan.as_ref().is_some_and(|plan| plan.is_partial()) }

    fn promotion(&self, state: &Snapshot, chosen: &BTreeMap<Id<{ Kind::App }>, Uuid>) -> Result<Promotion, RestoreError> {
        let changed = || RestoreError::Changed(self.environment.clone());
        let saved = self.reviewed.0.as_deref();
        saved.is_none_or(|plan| (&plan.environment, &plan.apps) == (&self.environment, &self.selected)).ok_or_else(changed)?;
        let resumed = saved.and_then(|plan| state.releases.get(plan.revision));
        let (target, source) = match self.release {
            None => {
                let app = self.selected.iter().exactly_one().map_err(|_| changed())?;
                (*chosen.get(app).ok_or_else(changed)?, None)
            }
            Some(revision) => match state.releases.history().find(|held| held.release.revision == revision) {
                Some(held) => {
                    let matches = |app: &Id<{ Kind::App }>| chosen.get(app).is_some_and(|id| held.apps.get(app) == Some(id));
                    let stays = |app: &Id<{ Kind::App }>| held.apps.contains_key(app) || self.apps.get(app).is_some_and(|Restored { from, to }| from == to);
                    let is_whole = held.apps.keys().all(matches) && chosen.keys().all(stays);
                    (self.selected.iter().all(matches) && (!self.selected.is_empty() || is_whole)).ok_or_else(changed)?;
                    (revision.id, held.release.source)
                }
                None => {
                    let held = resumed.filter(|_| state.releases.find(revision.id).is_none()).ok_or(RestoreError::Unknown(revision.id))?;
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
        let chosen = self.apps.iter().filter_map(|(app, restored)| Some((app.clone(), restored.to?))).collect();
        let promotion = Some(self.promotion(&state, &chosen)?);
        let intended = Intended::read(run, document, &self.environment, host).await?;
        let Self { environment, selected, reviewed: Kept(reviewed), .. } = self;
        let (document, contents) = declared(&intended.document, &environment, &state, &chosen, Some(&selected))?;
        if let Some(saved) = reviewed {
            return saved.resume(run, &document, host, &contents, promotion).await;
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
        self.apps.iter().map(|(app, restored)| (app.name(), restored)).try_for_each(|(app, Restored { from, to })| match (from, to) {
            (Some(from), Some(to)) if from == to => writeln!(out, "  {app} keeps release {to}"),
            (Some(from), Some(to)) => writeln!(out, "  {app} returns from release {from} to {to}"),
            (None, Some(to)) => writeln!(out, "  {app} returns to release {to}"),
            (_, None) => writeln!(out, "  {app} is removed, as that release did not run it"),
        })?;
        writeln!(out, "Data and the effects of tasks stay as they are. Restoring them is a separate operation.")?;
        self.plan.iter().try_for_each(|plan| write!(out, "{plan}"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Counts {
    Declared,
    Recorded,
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
    #[error("{0} has a declared schema either in that release or now, and not in both, so nobody recorded what that release uses there")]
    Schema(Box<Address>),
    #[error("{0} was renamed or removed after that release, and a rollback creates no empty one in its place")]
    Unrecorded(Box<Address>),
    #[error("the state of {0} changed after the rollback was planned")]
    Changed(Name),
    #[error("rollback {rollback} holds delivery for {environment}. Run `release resume {environment}` to allow the next promotion")]
    Held { environment: Name, rollback: Uuid },
}

impl From<RestoreError> for DeploymentError {
    fn from(error: RestoreError) -> Self {
        let (class, next) = match &error {
            RestoreError::Changed(environment) => (FailureClass::Retry, Some(SuggestedCall::StateHistory(environment.clone().into()).into())),
            RestoreError::Unapplied
            | RestoreError::NoHistory
            | RestoreError::Unknown(_)
            | RestoreError::UnresolvedEffects(_)
            | RestoreError::Schema(_)
            | RestoreError::Unrecorded(_)
            | RestoreError::Held { .. } => (FailureClass::Refused, None),
        };
        Self::raised(Recovery { class, next, .. }, error)
    }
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
    let intended = Intended::read(run, document, environment, host).await?;
    let (release, returned, covered) = chosen(&state, requested)?;
    let running = state.running();
    let kept = running.iter().filter(|(app, _)| intended.staying.programs.contains_key(&Address::from(*app))).map(|(app, id)| (app.clone(), *id));
    let chosen = kept.chain(returned).collect::<BTreeMap<_, _>>();
    let apps = running.keys().chain(chosen.keys()).unique().map(|app| (app.clone(), Restored { from: running.get(app).copied(), to: chosen.get(app).copied() })).collect();
    let selected = selected(&state, release, &apps, &covered);
    let (restored, contents) = declared(&intended.document, environment, &state, &chosen, Some(&selected))?;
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

pub(super) async fn recorded(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<Snapshot, DeploymentError> {
    let operator = Operator::connecting(run, document, Some(crate::definition::target::environment(document, environment)?), host);
    run.bounded(async || operator.state().await).await
}

// --- [REPAIR]

pub(crate) fn pin_containers(state: &Snapshot, named: &mut Environment) -> Result<(), DeploymentError> {
    let mut pinned = named.containers.iter_mut().filter_map(|container| Some((&mut container.image, Container::work(state.work(&Address::from(&container.id))?)?.image.as_ref()?)));
    pinned.try_for_each(|(image, recorded)| {
        *image = recorded.to_string().parse()?;
        Ok(())
    })
}

pub async fn reconcile(run: &Run, document: &Document, environment: &Name, host: &Host, revision: Uuid) -> Result<(), DeploymentError> {
    let state = recorded(run, document, environment, host).await?;
    let Some(release) = state.releases.whole().filter(|release| state.is_operated() && release.revision.id == revision) else { return Ok(()) };
    if state.releases.unfinished().any(|(holder, pending)| pending != release || *holder != environment_address()) {
        return Ok(());
    }
    if state.require_idle(environment, None).is_err() {
        return Ok(());
    }
    let current = crate::definition::target::environment(document, environment)?;
    let (continuing, ended) = Box::pin(continuing(run, document, environment, host, &state)).await?;
    let (mut retained, contents) = match continuing {
        continuing if !(continuing.is_empty() && state.waiting.is_empty() && ended.is_empty()) => declared(document, environment, &state, &continuing, None)?,
        _ if document.apps.iter().any(|app| current.runs(&app.id)) => return Ok(()),
        _ => (document.clone(), BTreeMap::new()),
    };
    let named = retained.environments.iter_mut().find(|named| named.id.name() == environment).ok_or_else(|| RestoreError::Changed(environment.clone()))?;
    let is_ended = |address: &Address| ended.contains(&Address::from(address.root().clone()));
    named.containers.retain(|container| !is_ended(&(&container.id).into()));
    named.daemons.retain(|daemon| !is_ended(&(&daemon.id).into()));
    named.routes.retain(|route| !route.target.declared().is_some_and(is_ended));
    named.place.retain(|rule| !matches!(&rule.workload, Workload::Declared(address) if is_ended(address)));
    pin_containers(&state, named)?;
    let proposal = Proposal::restoring(run, &retained, environment, host, &contents, &Apps::new(), Review::Repair(release.revision)).await?;
    let Applied { plan, outcome } = Box::pin(proposal.repair(run, state.fingerprint()?)).await?;
    let waits = |(address, needs): (&Address, &BTreeMap<Producer, Wait>)| {
        let is_importing = !needs.is_empty() && needs.keys().all(|producer| matches!(producer, Producer::Recorded(_)));
        is_importing || plan.awaiting_restore.contains_key(address)
    };
    let unfinished = (!outcome.withheld().all(waits)).then_some(DeploymentError::Unresolved("controller repair operations"));
    DeploymentError::all(outcome.into_errors().chain(unfinished).chain(plan.resolved().err()))
}

async fn continuing(run: &Run, document: &Document, environment: &Name, host: &Host, state: &Snapshot) -> Result<(BTreeMap<Id<{ Kind::App }>, Uuid>, BTreeSet<Address>), DeploymentError> {
    let (replaced, continuing) = state.running().into_iter().partition::<BTreeMap<_, _>, _>(|(app, _)| state.waiting.contains_key(&app.into()));
    if replaced.is_empty() && state.yielding.is_empty() {
        return Ok((continuing, BTreeSet::new()));
    }
    let named = crate::definition::target::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let reading = async || {
        let grants = Grants::read(&operator, Some(state)).await;
        Ok::<_, DeploymentError>((grants.waiting(state), grants.ended(named, state).await?))
    };
    let (waiting, ended) = run.bounded(reading).await?;
    let stays = |app: &Address| waiting.contains_key(app) || state.waiting.get(app).is_some_and(|release| release.refused.is_some());
    let former = replaced.into_iter().filter(|(app, _)| stays(&app.into()));
    Ok((continuing.into_iter().chain(former).filter(|(app, _)| !ended.contains(&Address::from(app))).collect(), ended))
}

// --- [SELECTION]

fn chosen(state: &Snapshot, requested: Option<Uuid>) -> Result<(Option<Revision>, BTreeMap<Id<{ Kind::App }>, Uuid>, BTreeSet<Address>), RestoreError> {
    state.releases.applied().ok_or(RestoreError::Unapplied)?;
    let whole = || BTreeSet::from([environment_address()]);
    let Some((wanted, covered)) = requested.map(|wanted| (wanted, whole())).or_else(|| state.releases.returning()) else {
        let committed = state.previous().ok_or(RestoreError::NoHistory)?;
        return Ok((Some(committed.release.revision), committed.apps, whole()));
    };
    let (release, returned, covered) = match state.releases.history().find(|committed| committed.release.revision.id == wanted) {
        Some(committed) => (Some(committed.release.revision), committed.apps, covered),
        None => {
            let (app, _) = requests(state).find(|(_, request)| request.id == wanted).ok_or(RestoreError::Unknown(wanted))?;
            (None, BTreeMap::from([(app.clone(), wanted)]), BTreeSet::from([Address::from(&app)]))
        }
    };
    let is_covered = |app: &Id<{ Kind::App }>| covers(&covered, &app.into());
    let beside = state.running().into_iter().filter(|(app, _)| !is_covered(app));
    let apps = beside.chain(returned.into_iter().filter(|(app, _)| is_covered(app))).collect();
    Ok((release, apps, covered))
}

fn selected(state: &Snapshot, release: Option<Revision>, apps: &BTreeMap<Id<{ Kind::App }>, Restored>, covered: &BTreeSet<Address>) -> Apps {
    let unfinished = state.releases.unfinished().filter(|(holder, _)| covers(covered, holder)).map(|(holder, _)| Id::try_from(holder).ok());
    let Some(pending) = unfinished.collect::<Option<BTreeSet<_>>>() else { return Apps::new() };
    let targeted = |app: &Id<{ Kind::App }>| {
        let address = Address::from(app).child(Segment::Release);
        covers(covered, &address) && (release.is_none() || state.record(&address).is_some_and(|record| record.open().is_some()))
    };
    let moved = apps.iter().filter(|(app, Restored { from, to })| from != to || targeted(app)).map(|(app, _)| app.clone());
    moved.chain(pending).map(|app| apps.get(&app)?.to.map(|_| app)).collect::<Option<_>>().unwrap_or_default()
}

fn requests(state: &Snapshot) -> impl Iterator<Item = (Id<{ Kind::App }>, &Request<Infrastructure>)> {
    let standing = state.apps().filter_map(|(app, record)| Some((app, record.current.as_ref()?)));
    standing.chain(state.released().filter_map(|(app, request)| Some((Id::try_from(app).ok()?, request))))
}

// --- [RETENTION]

pub(crate) async fn needed((state, jobs): (&Snapshot, &OpenJobs), builds: &Builds<'_>, engines: &BTreeMap<&Name, Option<(Docker, &Platform)>>, bound: NonZero<usize>) -> BTreeSet<Uuid> {
    let released = state.released().filter_map(|(_, request)| {
        let release = Release::read(request)?;
        let images = release.running.images.iter().filter_map(|(target, digest)| Some(Either::Left((target.try_as_machine_ref()?.name().clone(), digest.clone()))));
        Some((images.chain(release.published().map(Either::Right)).collect::<Vec<_>>(), request.id))
    });
    let released = released.collect::<Vec<_>>();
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
    imaged.chain(state.retained(jobs).iter().filter(|release| release.runs()).map(|release| release.request.id)).collect()
}

// --- [DEFINITION]

pub fn standing(document: Document, environment: &Name, state: &Snapshot) -> Result<Document, DeploymentError> {
    let running = state.running();
    if running.is_empty() && state.waiting.is_empty() { Ok(document) } else { declared(&document, environment, state, &running, None).map(|(standing, _)| standing) }
}

pub(crate) fn declared(
    document: &Document,
    environment: &Name,
    state: &Snapshot,
    chosen: &BTreeMap<Id<{ Kind::App }>, Uuid>,
    rollback: Option<&Apps>,
) -> Result<(Document, BTreeMap<Name, Release>), DeploymentError> {
    let is_held = |address: &Address| state.record(address).is_some_and(|record| record.current.is_some());
    let retained = requests(state).filter(|(app, request)| chosen.get(app) == Some(&request.id)).collect::<BTreeMap<_, _>>();
    let held = chosen.iter().map(|(app, id)| {
        let request = retained.get(app).ok_or(RestoreError::Unknown(*id))?;
        let release = Release::read(request).ok_or(RestoreError::Unknown(*id))?;
        if rollback.is_some_and(|selected| selected.is_empty() || selected.contains(app)) {
            let ran_since = state.runs_of(&app.into()).into_iter().find(|(task, run)| release.running.last_runs.get(task) != Some(run));
            ran_since.map_or(Ok(()), |(task, _)| Err(RestoreError::UnresolvedEffects(Box::new(task))))?;
            let contents = &release.contents;
            let databases = contents.app.resources.keys().filter_map(|key| contents.app.address(key));
            let mut databases = databases.filter(|database| database.kind() == Kind::Database && is_held(database));
            let changed = databases.find(|database| contents.schema(database).is_some() != applied(state, database).is_some());
            changed.map_or(Ok(()), |owner| Err(RestoreError::Schema(Box::new(owner))))?;
        }
        Ok((app.name().clone(), release))
    });
    let held = held.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
    let waiting = state.waiting.values().filter(|_| rollback.is_none()).filter_map(WaitingVersion::release).map(|release| (release.contents.app.id.name().clone(), release));
    let waiting = waiting.filter(|(app, _)| !held.contains_key(app)).collect();
    compose(document, environment, state, (held, waiting), (true, if rollback.is_some() { Counts::Declared } else { Counts::Recorded }))
}

pub(crate) fn serving(document: &Document, environment: &Name, state: &Snapshot, other: Option<(&Id<{ Kind::App }>, &ReleaseVersion<'_>)>) -> Result<Document, DeploymentError> {
    let releases = state.apps().filter_map(|(app, _)| {
        let (_, versions) = state.versions(&app);
        let ReleaseVersion { contents, images, inputs, .. } = other.filter(|(of, _)| **of == app).map(|(_, release)| *release).or(versions.candidate).or(versions.stable)?;
        Some((app.name().clone(), Release { contents: contents.clone(), running: Running { images: images.clone(), inputs: inputs.cloned(), ..Running::default() } }))
    });
    let (mut document, _) = compose(document, environment, state, (releases.collect(), BTreeMap::new()), (true, Counts::Recorded))?;
    document.environments.iter_mut().filter(|declared| declared.id.name() == environment).try_for_each(|declared| pin_containers(state, declared))?;
    Ok(document)
}

pub(crate) fn recovery(document: &Document, named: &Environment, state: &Snapshot, apps: &Apps) -> Result<(Document, BTreeMap<Name, Release>), DeploymentError> {
    let releases = apps.iter().filter_map(|app| Release::read(state.record(&Address::from(app).child(Segment::Release))?.current.as_ref()?));
    let releases = releases.map(|release| (release.contents.app.id.name().clone(), release)).collect();
    let (mut document, releases) = compose(document, named.id.name(), state, (releases, BTreeMap::new()), (false, Counts::Recorded))?;
    document.environments.iter_mut().filter(|declared| declared.id == named.id).try_for_each(|declared| pin_containers(state, declared))?;
    Ok((document, releases))
}

pub(crate) fn compose(
    document: &Document,
    environment: &Name,
    state: &Snapshot,
    (released, waiting): (BTreeMap<Name, Release>, BTreeMap<Name, Release>),
    (is_exhaustive, counts): (bool, Counts),
) -> Result<(Document, BTreeMap<Name, Release>), DeploymentError> {
    let recorded = released.keys().cloned().collect::<BTreeSet<_>>();
    let held = released.into_iter().chain(waiting).collect::<BTreeMap<_, _>>();
    let mut restored = document.clone();
    restored.apps.retain(|app| !held.contains_key(app.id.name()));
    restored.apps.extend(held.values().map(|release| release.contents.app.clone()));
    let named = restored.environments.iter_mut().find(|declared| declared.id.name() == environment).ok_or_else(|| RestoreError::Changed(environment.clone()))?;
    let remaining = without_apps(named, |app| is_exhaustive || held.contains_key(app));
    let place = held.values().flat_map(|release| places(&release.contents, &named.place, state, counts)).collect::<Vec<_>>();
    let apps = is_exhaustive.then(|| held.values().map(|release| release.contents.app.id.clone()).collect());
    *named = Environment { apps: apps.or_else(|| named.apps.take()), ..remaining };
    named.place.extend(place);
    for Release { contents: Contents { overrides, routes, .. }, .. } in held.values() {
        named.overrides.extend_from_slice(overrides);
        named.routes.extend_from_slice(routes);
    }
    let mut project = restored.compile()?.into_document();
    let view = View { document: &project, environment: project.environment(environment) };
    let is_foreign = |app: &App, key: &Key| matches!(view.binding(app, key), Some((_, Binding::Granted(_) | Binding::Endpoint(_))));
    let requested = project.apps.iter().filter(|app| recorded.contains(app.id.name()));
    let requested = requested.flat_map(|app| app.resources.iter().filter(|(key, _)| !is_foreign(app, key)).map(|(key, request)| (request, request.address(&app.id, key))));
    let mut stored = requested.filter(|(request, address)| address.kind() != Kind::Cache && request.options().is_some() && request.queue_role() != Some(Role::Sender));
    let unrecorded = stored.find(|(_, address)| state.record(address).is_none_or(|record| record.current.is_none()));
    unrecorded.map_or(Ok(()), |(_, address)| Err(RestoreError::Unrecorded(Box::new(address))))?;
    project.apps = project.apps.iter().map(|app| governed(app, document, state)).collect();
    Ok((project, held))
}

fn places(Contents { app, place, .. }: &Contents, declared: &[Place], state: &Snapshot, counts: Counts) -> Vec<Place> {
    let own = Address::from(&app.id);
    let is_run = |workload: &Address| match workload.kind() {
        Kind::App => *workload == own,
        Kind::Process => ProcessReference::try_from(workload).is_ok_and(|reference| reference.app == app.id && app.process(&reference.process).is_some()),
        _ => app.resources.keys().any(|key| app.address(key).as_ref() == Some(workload)),
    };
    let rules = |stated: &[Place]| stated.iter().filter_map(|rule| Some((rule.workload.declared().filter(|workload| is_run(workload))?.clone(), rule.clone()))).collect::<BTreeMap<_, _>>();
    let (declared, sized) = (rules(declared), rules(place));
    let recorded = |workload: &Address| {
        let (_, replicas) = state.replicas.iter().filter(|(process, _)| counts == Counts::Recorded && workload.contains(process)).exactly_one().ok()?;
        NonZero::new(u16::try_from(replicas.desired.copies).ok()?).map(Replicas::Count)
    };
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

pub(super) fn governed(app: &App, document: &Document, state: &Snapshot) -> App {
    let current = document.app(app.id.name());
    let recorded = |address: &Address| ResourceOptions { protect: state.record(address).and_then(|record| record.current.as_ref()).is_some_and(|request| request.protected), .. };
    let options = current.map_or_else(|| recorded(&Address::from(&app.id).child(Segment::Release)), |held| held.options.clone());
    let resources = app.resources.iter().map(|(key, request)| {
        let stated = current.and_then(|held| held.resources.get(key)?.options().cloned());
        (key.clone(), request.clone().managed(stated.unwrap_or_else(|| recorded(&request.address(&app.id, key)))))
    });
    App { resources: resources.collect(), options, ..app.clone() }
}
