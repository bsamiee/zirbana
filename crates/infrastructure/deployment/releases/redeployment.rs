use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join;
use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::source::Source;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_state::Scope;

use super::versions::governed;
use crate::definition::target::Apps;
use crate::errors::{both, refused};
use crate::operator::{Claimed, Operator};
use crate::plan::{Intended, Origin, Provenance, ReleaseRequest, VersionChange};
use crate::state::release::Release;
use crate::state::{Committed, DeploymentIdentity, Snapshot, covers, environment_address};
use crate::{Classified, DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
#[expect(clippy::module_name_repetitions, reason = "`Error` alone names no source where readers import it")]
pub enum RedeploymentError {
    #[error("the state holds no release {0}. An `apply` forgets a release once no machine and no registry has its image")]
    Unknown(Uuid),
    #[error("{0} ran a task after that release. It may have changed data or produced effects that require recovery")]
    UnresolvedEffects(Box<Address>),
}

impl Classified for RedeploymentError {
    fn class(&self) -> FailureClass { FailureClass::Refused }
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Operator<'run> {
    pub async fn intended(&self, request: impl Into<ReleaseRequest>) -> Result<Intended<'run>, DeploymentError> {
        let request: ReleaseRequest = request.into();
        let recorded = async || {
            let state = self.state().await?;
            state.require_unchanged(request.basis, self.name())?;
            Ok::<_, DeploymentError>(state)
        };
        let intended = match &request.provenance.origin {
            Origin::Definition => self.declared().await?,
            Origin::History { .. } => {
                let (state, declared) = (recorded().await?, self.declared().await?);
                let versions = request.provenance.apps.iter().filter_map(|(app, change)| Some((app.clone(), change.to?))).collect();
                self.with_document(&declared.document)?.returning(&state, &versions, &request.apps)?
            }
            Origin::Environment { .. } => {
                let state = recorded().await?;
                let version = |app: &App| request.promoted.get(app.id.name()).map_or_else(|| app.clone(), |release| governed(&release.contents.app, self.document, &state));
                let document = Document { apps: self.document.apps.iter().map(version).collect(), ..self.document.clone() }.compile()?.into_document();
                self.with_document(&document)?.declared().await?.into_owned()
            }
        };
        Ok(Intended { request, ..intended })
    }

    // --- [ROLLBACK]

    pub async fn rollback(&self, requested: Option<Uuid>) -> Result<Intended<'static>, DeploymentError> {
        let (state, declared) = (self.state().await?, self.declared().await?);
        let whole = || BTreeSet::from([environment_address()]);
        let target = requested.map(|target| (target, whole())).or_else(|| state.releases.returning());
        let committed = match &target {
            Some((target, _)) => state.releases.history().find(|committed| committed.release.revision.id == *target),
            None => state.previous(),
        };
        let (release, restores, commit, former, covered) = match (committed, target) {
            (Some(Committed { release: DeploymentIdentity { revision, source, .. }, apps, .. }), target) =>
                (Some(revision), revision.id, source, apps, target.map_or_else(whole, |(_, covered)| covered)),
            (None, Some((restores, _))) => {
                let (app, _) = state.app_requests().find(|(_, request)| request.id == restores).ok_or(RedeploymentError::Unknown(restores))?;
                let covered = BTreeSet::from([Address::from(&app)]);
                (None, restores, None, BTreeMap::from([(app, restores)]), covered)
            }
            (None, None) => return Err(DeploymentError::reported(FailureClass::Refused, "there is no earlier release")),
        };

        let is_covered = |app: &Id<{ Kind::App }>| covers(&covered, &app.into());
        let (running, staying) = (state.running(), declared.undeclared().map(|(owner, _)| owner).collect::<BTreeSet<_>>());
        let kept = running.iter().filter(|(app, _)| staying.contains(&Address::from(*app)) || !is_covered(app));
        let versions = kept.chain(former.iter().filter(|(app, _)| is_covered(app))).map(|(app, id)| (app.clone(), *id)).collect::<BTreeMap<_, _>>();
        let changes = running.keys().chain(versions.keys()).unique().map(|app| (app.clone(), VersionChange { from: running.get(app).copied(), to: versions.get(app).copied() }));
        let apps = changes.collect::<BTreeMap<_, _>>();

        let is_open = |app: &Id<{ Kind::App }>| is_covered(app) && (release.is_none() || state.record(&Address::from(app).child(Segment::Release)).is_some_and(|record| record.open().is_some()));
        let changing = apps.iter().filter(|(app, VersionChange { from, to })| from != to || is_open(app)).map(|(app, _)| Some(app.clone()));
        let unfinished = state.releases.unfinished().filter(|(holder, _)| covers(&covered, holder)).map(|(holder, _)| Id::try_from(holder).ok());
        let selected = changing.chain(unfinished).map(|app| app.filter(|app| apps.get(app).is_some_and(|change| change.to.is_some()))).collect::<Option<Apps>>().unwrap_or_default();
        let provenance = Provenance { origin: Origin::History { release, restores }, commit, apps };
        let request = ReleaseRequest { apps: selected, provenance, basis: Some(state.fingerprint()?), ..ReleaseRequest::default() };
        Ok(self.intended(request).await?.into_owned())
    }

    pub async fn resume_delivery(&self) -> Result<Resumed, DeploymentError> {
        let resuming = async |claimed: &Claimed<'_>| Ok(claimed.claim.update(|state| state.rollback_hold.take()).await?);
        let rollback = self.claimed(Scope::write([environment_address()]), format_args!("release resume {}", self.name()), resuming).await?;
        Ok(Resumed { environment: self.name().clone(), rollback })
    }

    // --- [PROMOTION]

    pub async fn promotion(&self, from: &Name, apps: &Apps) -> Result<Intended<'static>, DeploymentError> { Ok(self.intended(self.tested(from, apps).await?).await?.into_owned()) }

    pub(crate) async fn tested(&self, from: &Name, apps: &Apps) -> Result<ReleaseRequest, DeploymentError> {
        let environment = self.name();
        require_apart(from, environment)?;
        let origin = self.operator(from)?;
        let (state, source) = join(self.state(), origin.state()).await;
        let (state, source) = both(state, source)?;
        let runs = |app: &Id<{ Kind::App }>| self.app(app).is_ok();
        let released = source.apps().filter(|(_, record)| !record.is_vacant()).map(|(app, _)| app);
        let (chosen, staying) = if apps.is_empty() { released.partition::<Apps, _>(runs) } else { (apps.clone(), Apps::new()) };
        let running = state.running();
        let choosing = chosen.iter().map(|app| {
            runs(app).ok_or_else(|| refused(&app.into(), format!("{environment} does not run it. Add it to the definition of that environment first")))?;
            let (id, release) = tested_release(&source, from, app)?;
            Ok::<_, DeploymentError>(((app.clone(), VersionChange { from: running.get(app).copied(), to: Some(id) }), (app.name().clone(), release)))
        });
        let (changes, promoted): (BTreeMap<_, _>, BTreeMap<_, _>) = DeploymentError::collected(choosing)?;
        (!chosen.is_empty()).ok_or_else(|| DeploymentError::refused(from, format!("runs no release that {environment} runs too")))?;
        let provenance = Provenance { origin: Origin::Environment { name: from.clone(), staying }, apps: changes, ..Provenance::default() };
        Ok(ReleaseRequest { apps: chosen, provenance, promoted, basis: Some(state.fingerprint()?) })
    }
}

impl Snapshot {
    pub(crate) fn require_delivery(&self, environment: &Name) -> Result<(), DeploymentError> {
        let held = |rollback| DeploymentError::refused(environment, format!("rollback {rollback} holds its delivery. Run `release resume {environment}` to allow the next promotion"));
        self.rollback_hold.map_or(Ok(()), |rollback| Err(held(rollback)))
    }
}

pub(super) fn require_apart(from: &Name, environment: &Name) -> Result<(), DeploymentError> {
    (from != environment).ok_or_else(|| DeploymentError::refused(from, "is both the source and the target of the promotion. Name two environments"))
}

pub(crate) fn changed_schemas(promoted: &BTreeMap<Name, Release>, declared: BTreeMap<Address, String>) -> impl Iterator<Item = DeploymentError> {
    let release = |database: &Address| promoted.get(database.root().try_as_app_ref()?);
    let changed = declared.into_iter().filter(move |(owner, digest)| release(owner).is_some_and(|release| release.contents.schema(owner) != Some(digest.as_str())));
    changed.map(|(owner, _)| refused(&owner, "the checkout declares another schema than the promoted release was tested with. Check out the files of that release and plan again"))
}

fn tested_release(state: &Snapshot, from: &Name, app: &Id<{ Kind::App }>) -> Result<(Uuid, Release), DeploymentError> {
    let unreleased = || refused(&app.into(), format!("{from} has no completed release of it. Apply it there first"));
    let record = state.record(&Address::from(app).child(Segment::Release)).ok_or_else(unreleased)?;
    let unfinished = || format!("a release of it is still open in {from}. Promote it once `zirbana release status {from}` shows it as complete");
    record.open().map_or(Ok(()), |_| Err(refused(&app.into(), unfinished())))?;
    let (id, release) = record.current.as_ref().and_then(|request| Some((request.id, Release::read(request)?))).ok_or_else(unreleased)?;
    let is_stored = matches!(release.contents.app.source, Source::Image(_)) || release.contents.repository.is_some();
    let unpublished = || format!("{from} released it without a registry, so its image is on the machines of {from} alone. Declare a `registry` for {from} and apply it there again");
    is_stored.then_some((id, release)).ok_or_else(|| refused(&app.into(), unpublished()))
}
