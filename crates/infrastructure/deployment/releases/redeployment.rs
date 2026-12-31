use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join;
use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::source::Source;
use zirbana::declaration::Lookup;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_code_hosts::Commit;
use zirbana_state::Scope;
use zirbana_state::records::{Fingerprint, Revision};

use super::versions::governed;
use super::{Applied, Terms};
use crate::definition::target::Apps;
use crate::errors::{Recovery, both};
use crate::operator::{Claimed, Operator};
use crate::plan::report::Plan;
use crate::plan::{Executable, Intended, Proposal, Purpose, Review};
use crate::state::release::{Release, Schema};
use crate::state::{Snapshot, covers, environment_address};
use crate::{DeploymentError, FailureClass, SuggestedCall};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VersionChange {
    pub from: Option<Uuid>,
    pub to: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum Origin {
    History {
        release: Option<Revision>,
        restores: Uuid,
        #[schemars(with = "Option<String>")]
        source: Option<Commit>,
    },
    Environment {
        name: Name,
        staying: Apps,
    },
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VersionPlan {
    backend: Name,
    pub(crate) environment: Name,
    pub origin: Origin,
    basis: Fingerprint,
    moves: BTreeMap<Address, Address>,
    pub apps: BTreeMap<Id<{ Kind::App }>, VersionChange>,
    selected: Apps,
    #[serde(skip)]
    deployment: Option<Box<Plan>>,
}

impl VersionPlan {
    pub fn is_partial(&self) -> bool { self.deployment.as_ref().is_some_and(|plan| plan.is_partial()) }

    pub fn returning(&self) -> impl Iterator<Item = Uuid> { self.apps.values().filter_map(|change| change.to) }
}

impl fmt::Display for VersionPlan {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { backend, environment, origin, apps, deployment, .. } = self;
        match origin {
            Origin::History { release: Some(release), .. } => writeln!(out, "Rollback of {backend}.{environment} to release {release}"),
            Origin::History { release: None, .. } => writeln!(out, "Rollback of {backend}.{environment}"),
            Origin::Environment { name, .. } => writeln!(out, "Promotion of {backend}.{name} to {environment}"),
        }?;
        apps.iter().map(|(app, change)| (app.name(), change)).try_for_each(|(app, VersionChange { from, to })| match (from, to) {
            (Some(from), Some(to)) if from == to => writeln!(out, "  {app} keeps release {to}"),
            (Some(from), Some(to)) => writeln!(out, "  {app} gets release {to} in place of {from}"),
            (None, Some(to)) => writeln!(out, "  {app} gets release {to}"),
            (_, None) => writeln!(out, "  {app} is removed, as that release did not run it"),
        })?;
        match origin {
            Origin::History { .. } => writeln!(out, "Data and the effects of tasks stay as they are. Restoring them is a separate operation."),
            Origin::Environment { name, staying } => {
                staying.iter().try_for_each(|app| writeln!(out, "  {} stays in {name}, as {environment} does not run it", app.name()))?;
                writeln!(out, "Settings, placement, routes and secrets are those of {environment}.")
            }
        }?;
        deployment.iter().try_for_each(|plan| write!(out, "{plan}"))
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Redeployment {
    pub plan: VersionPlan,
    pub(crate) executable: Option<Box<Executable>>,
    pub(crate) releases: BTreeMap<Name, Release>,
}

impl Redeployment {
    pub async fn apply(self, operator: &Operator<'_>) -> Result<Applied, DeploymentError> {
        let Self { plan: VersionPlan { backend, environment, origin, basis, moves, apps, selected, .. }, executable, releases } = self;
        ((&backend, &environment) == (&operator.document.backend, operator.name())).ok_or_else(|| RedeploymentError::Elsewhere { backend, environment: environment.clone() })?;
        let state = operator.state().await?;
        let is_current = executable.is_some() || basis == state.fingerprint()? && state.unreviewed_move(&moves).is_none();
        is_current.ok_or_else(|| {
            let next = SuggestedCall::StateHistory(environment.clone().into());
            DeploymentError::raised(Recovery { class: FailureClass::Retry, next: Some(next.into()), .. }, RedeploymentError::Changed(environment))
        })?;
        let (intended, terms) = match origin {
            Origin::History { restores, source, .. } => {
                let versions = apps.into_iter().filter_map(|(app, change)| Some((app, change.to?))).collect();
                let declared = operator.intended().await?;
                (operator.with_document(&declared.document)?.returning(&state, &versions, &selected)?, Terms { source, restores: Some(restores), .. })
            }
            Origin::Environment { .. } => (operator.promoting(&state, releases).await?, Terms { .. }),
        };
        let purpose = executable.as_deref().map_or(Purpose::Release, Purpose::Execute);
        let proposal = operator.plan(&intended, Review { purpose, ..(&selected).into() }).await?;
        Box::pin(proposal.under(Terms { expected: executable.is_none().then_some(basis), ..terms }).apply()).await
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
#[expect(clippy::module_name_repetitions, reason = "`Error` alone names no source where readers import it")]
pub enum RedeploymentError {
    #[error("the state of {0} changed after this was planned")]
    Changed(Name),
    #[error("this was planned for {environment} of the backend {backend}")]
    Elsewhere { backend: Name, environment: Name },

    // --- [HISTORY]
    #[error("the environment has no applied release")]
    Unapplied,
    #[error("there is no earlier release")]
    NoHistory,
    #[error("the state holds no release {0}. An `apply` forgets a release once no machine and no registry has its image")]
    Unknown(Uuid),
    #[error("{0} ran a task after that release. It may have changed data or produced effects that require recovery")]
    UnresolvedEffects(Box<Address>),
    #[error("{0} has a declared schema either in that release or now, and not in both, so nobody recorded what that release uses there")]
    UnrecordedSchema(Box<Address>),
    #[error("{0} was renamed or removed after that release, and a rollback creates no empty one in its place")]
    Unrecorded(Box<Address>),
    #[error("rollback {rollback} holds delivery for {environment}. Run `release resume {environment}` to allow the next promotion")]
    Held { environment: Name, rollback: Uuid },

    // --- [ENVIRONMENTS]
    #[error("{0} is both the source and the target of the promotion. Name two environments")]
    Itself(Name),
    #[error("{from} runs no release that {environment} runs too")]
    Nothing { from: Name, environment: Name },
    #[error("{from} has no completed release of it. Apply it there first")]
    Unreleased { from: Name },
    #[error("a release of it is still open in {from}. Promote it once `zirbana release status {from}` shows it as complete")]
    Unfinished { from: Name },
    #[error("{environment} does not run it. Add it to the definition of that environment first")]
    Undeclared { environment: Name },
    #[error("{from} released it without a registry, so its image is on the machines of {from} alone. Declare a `registry` for {from} and apply it there again")]
    Unpublished { from: Name },
    #[error("the checkout declares another schema than the promoted release was tested with. Check out the files of that release and plan again")]
    Untested,
    #[error("a promoted app needs it, and it does not run there yet. Name it too, so that its tested release goes along")]
    Unstarted,
}

impl From<RedeploymentError> for DeploymentError {
    fn from(error: RedeploymentError) -> Self { Self::foreign(FailureClass::Refused, error) }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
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

// --- [SOURCES]

struct Former {
    origin: Origin,
    apps: BTreeMap<Id<{ Kind::App }>, Uuid>,
    covered: BTreeSet<Address>,
}

impl Former {
    fn new(state: &Snapshot, requested: Option<Uuid>) -> Result<Self, RedeploymentError> {
        state.releases.applied().ok_or(RedeploymentError::Unapplied)?;
        let whole = || BTreeSet::from([environment_address()]);
        let target = requested.map(|target| (target, whole())).or_else(|| state.releases.returning());
        let committed = match &target {
            Some((target, _)) => state.releases.history().find(|committed| committed.release.revision.id == *target),
            None => Some(state.previous().ok_or(RedeploymentError::NoHistory)?),
        };
        let (origin, returning, covered) = match (committed, target) {
            (Some(committed), target) => {
                let release = committed.release;
                (Origin::History { release: Some(release.revision), restores: release.revision.id, source: release.source }, committed.apps, target.map_or_else(whole, |(_, covered)| covered))
            }
            (None, Some((restores, _))) => {
                let (app, _) = state.app_requests().find(|(_, request)| request.id == restores).ok_or(RedeploymentError::Unknown(restores))?;
                (Origin::History { release: None, restores, source: None }, BTreeMap::from([(app.clone(), restores)]), BTreeSet::from([Address::from(&app)]))
            }
            (None, None) => return Err(RedeploymentError::NoHistory),
        };
        let is_covered = |app: &Id<{ Kind::App }>| covers(&covered, &app.into());
        let beside = state.running().into_iter().filter(|(app, _)| !is_covered(app));
        let apps = beside.chain(returning.into_iter().filter(|(app, _)| is_covered(app))).collect();
        Ok(Self { origin, apps, covered })
    }

    fn selected(&self, state: &Snapshot, apps: &BTreeMap<Id<{ Kind::App }>, VersionChange>) -> Apps {
        let unfinished = state.releases.unfinished().filter(|(holder, _)| covers(&self.covered, holder)).map(|(holder, _)| Id::try_from(holder).ok());
        let Some(pending) = unfinished.collect::<Option<BTreeSet<_>>>() else { return Apps::new() };
        let is_alone = matches!(self.origin, Origin::History { release: None, .. });
        let targeted = |app: &Id<{ Kind::App }>| {
            let address = Address::from(app).child(Segment::Release);
            covers(&self.covered, &address) && (is_alone || state.record(&address).is_some_and(|record| record.open().is_some()))
        };
        let changing = apps.iter().filter(|(app, VersionChange { from, to })| from != to || targeted(app)).map(|(app, _)| app.clone());
        changing.chain(pending).map(|app| apps.get(&app)?.to.map(|_| app)).collect::<Option<_>>().unwrap_or_default()
    }
}

pub(crate) struct Tested {
    apps: BTreeMap<Id<{ Kind::App }>, Uuid>,
    staying: Apps,
    pub releases: BTreeMap<Name, Release>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    // --- [ROLLBACK]

    pub async fn rollback(&self, requested: Option<Uuid>) -> Result<Redeployment, DeploymentError> {
        let (state, declared) = (self.state().await?, self.intended().await?);
        let former = Former::new(&state, requested)?;
        let (running, staying) = (state.running(), declared.undeclared().map(|(owner, _)| owner).collect::<BTreeSet<_>>());
        let kept = running.iter().filter(|(app, _)| staying.contains(&Address::from(*app)));
        let versions = kept.chain(&former.apps).map(|(app, id)| (app.clone(), *id)).collect::<BTreeMap<_, _>>();
        let apps = running.keys().chain(versions.keys()).unique().map(|app| (app.clone(), VersionChange { from: running.get(app).copied(), to: versions.get(app).copied() })).collect();
        let selected = former.selected(&state, &apps);
        let intended = self.with_document(&declared.document)?.returning(&state, &versions, &selected)?;
        self.redeployment(state, former.origin, apps, selected, intended).await
    }

    pub async fn resume_delivery(&self) -> Result<Resumed, DeploymentError> {
        let resuming = async |claimed: &Claimed<'_>| claimed.claim.update(|state| Ok::<_, DeploymentError>(state.rollback_hold.take())).await;
        let rollback = self.claimed(Scope::write([environment_address()]), format_args!("release resume {}", self.name()), resuming).await?;
        Ok(Resumed { environment: self.name().clone(), rollback })
    }

    // --- [PROMOTION]

    pub async fn promotion(&self, from: &Name, apps: Apps) -> Result<Redeployment, DeploymentError> {
        let (state, tested) = join(self.state(), self.tested(from, &apps)).await;
        let (state, Tested { apps, staying, releases }) = both(state, tested)?;
        let running = state.running();
        let apps = apps.into_iter().map(|(app, release)| (app.clone(), VersionChange { from: running.get(&app).copied(), to: Some(release) })).collect::<BTreeMap<_, _>>();
        let (selected, intended) = (apps.keys().cloned().collect(), self.promoting(&state, releases).await?);
        self.redeployment(state, Origin::Environment { name: from.clone(), staying }, apps, selected, intended).await
    }

    pub(crate) async fn tested(&self, from: &Name, apps: &Apps) -> Result<Tested, DeploymentError> {
        let environment = self.name();
        (from != environment).ok_or_else(|| RedeploymentError::Itself(from.clone()))?;
        let source = self.operator(from)?.state().await?;
        let runs = |app: &Id<{ Kind::App }>| self.environment.runs(app) && self.document.apps.find(app.name()).is_some();
        let released = source.apps().filter(|(_, record)| !record.is_vacant()).map(|(app, _)| app);
        let (chosen, staying) = if apps.is_empty() { released.partition::<Apps, _>(runs) } else { (apps.clone(), Apps::new()) };
        let undeclared = || RedeploymentError::Undeclared { environment: environment.clone() };
        let choosing = chosen.into_iter().map(|app| {
            let tested = runs(&app).ok_or_else(undeclared).and_then(|()| tested_release(&source, from, &app));
            let (id, release) = tested.map_err(|error| DeploymentError::from(error).at(&app))?;
            Ok::<_, DeploymentError>(((app.clone(), id), (app.name().clone(), release)))
        });
        let (apps, releases): (BTreeMap<_, _>, BTreeMap<_, _>) = DeploymentError::collected(choosing)?.into_iter().unzip();
        (!apps.is_empty()).ok_or_else(|| RedeploymentError::Nothing { from: from.clone(), environment: environment.clone() })?;
        Ok(Tested { apps, staying, releases })
    }

    pub(crate) async fn promoting(&self, state: &Snapshot, releases: BTreeMap<Name, Release>) -> Result<Intended<'static>, DeploymentError> {
        let version = |app: &App| releases.get(app.id.name()).map_or_else(|| app.clone(), |release| governed(&release.contents.app, self.document, state));
        let document = Document { apps: self.document.apps.iter().map(version).collect(), ..self.document.clone() }.compile()?.into_document();
        Ok(self.with_document(&document)?.intended().await?.promoting(releases))
    }

    // --- [REVIEW]

    async fn redeployment(&self, state: Snapshot, origin: Origin, apps: BTreeMap<Id<{ Kind::App }>, VersionChange>, selected: Apps, intended: Intended<'_>) -> Result<Redeployment, DeploymentError> {
        let Proposal { plan, executable, .. } = self.plan(&intended, Review::from(&selected).saving()).await?;
        let basis = state.fingerprint()?;
        let plan = VersionPlan { backend: self.document.backend.clone(), environment: self.name().clone(), origin, basis, moves: state.moving, apps, selected, deployment: Some(Box::new(plan)) };
        Ok(Redeployment { plan, executable, releases: intended.promoted })
    }
}

impl Snapshot {
    pub(crate) fn require_delivery(&self, environment: &Name) -> Result<(), RedeploymentError> {
        self.rollback_hold.map_or(Ok(()), |rollback| Err(RedeploymentError::Held { environment: environment.clone(), rollback }))
    }
}

pub(crate) fn changed_schemas(promoted: &BTreeMap<Name, Release>, declared: impl Iterator<Item = Schema>) -> impl Iterator<Item = DeploymentError> {
    let release = |database: &Address| promoted.get(database.root().try_as_app_ref()?);
    let changed = declared.filter(move |schema| release(&schema.owner).is_some_and(|release| release.contents.schema(&schema.owner) != Some(schema.digest.as_str())));
    changed.map(|schema| DeploymentError::from(RedeploymentError::Untested).at(schema.owner))
}

fn tested_release(state: &Snapshot, from: &Name, app: &Id<{ Kind::App }>) -> Result<(Uuid, Release), RedeploymentError> {
    let unreleased = || RedeploymentError::Unreleased { from: from.clone() };
    let record = state.record(&Address::from(app).child(Segment::Release)).ok_or_else(unreleased)?;
    record.open().map_or(Ok(()), |_| Err(RedeploymentError::Unfinished { from: from.clone() }))?;
    let (id, release) = record.current.as_ref().and_then(|request| Some((request.id, Release::read(request)?))).ok_or_else(unreleased)?;
    let is_stored = matches!(release.contents.app.source, Source::Image(_)) || release.contents.repository.is_some();
    is_stored.then_some((id, release)).ok_or_else(|| RedeploymentError::Unpublished { from: from.clone() })
}
