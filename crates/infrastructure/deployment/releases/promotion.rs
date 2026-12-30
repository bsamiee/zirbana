use core::{fmt, iter};
use std::borrow::Cow;
use std::collections::BTreeMap;

use futures::future::join;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::app::source::Source;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};

use super::Applied;
use super::rollback::{governed, recorded};
use crate::definition::disclosure::Kept;
use crate::definition::target::{self, Apps};
use crate::errors::both;
use crate::host::{Host, Run};
use crate::plan::report::Plan;
use crate::plan::{Executable, Intended, Proposal, Review};
use crate::state::Snapshot;
use crate::state::release::{Release, Schema};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Promoted {
    pub release: Uuid,
    pub replaces: Option<Uuid>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Promotion {
    backend: Name,
    from: Name,
    pub(crate) environment: Name,
    apps: BTreeMap<Id<{ Kind::App }>, Promoted>,
    staying: Apps,
    #[serde(skip)]
    pub(crate) releases: Kept<BTreeMap<Name, Release>>,
    #[serde(skip)]
    pub(crate) reviewed: Kept<Option<Box<Executable>>>,
    #[serde(skip)]
    plan: Option<Box<Plan>>,
}

impl Promotion {
    #[must_use]
    pub const fn apps(&self) -> &BTreeMap<Id<{ Kind::App }>, Promoted> { &self.apps }

    #[must_use]
    pub fn is_partial(&self) -> bool { self.plan.as_ref().is_some_and(|plan| plan.is_partial()) }

    #[must_use]
    pub const fn is_reviewed(&self) -> bool { self.reviewed.0.is_some() }

    pub async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<Applied, DeploymentError> {
        let Self { backend, environment, apps, releases: Kept(releases), reviewed: Kept(reviewed), .. } = self;
        (backend == document.backend).ok_or(Unpromotable::Backend(backend))?;
        let state = recorded(run, document, &environment, host).await?;
        let intended = carrying(run, document, (&environment, &state), releases, host).await?;
        let review = reviewed.as_deref().map_or(Review::Direct, Review::Execute);
        let proposal = Proposal::planned(run, &intended, &apps.into_keys().collect(), host, review).await?;
        Box::pin(proposal.apply_resolved(run, None)).await
    }
}

impl fmt::Display for Promotion {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { backend, from, environment, apps, staying, plan, .. } = self;
        writeln!(out, "Promotion of {backend}.{from} to {environment}")?;
        apps.iter().map(|(app, promoted)| (app.name(), promoted)).try_for_each(|(app, Promoted { release, replaces })| match replaces {
            Some(former) => writeln!(out, "  {app} gets release {release} in place of {former}"),
            None => writeln!(out, "  {app} gets release {release}"),
        })?;
        staying.iter().try_for_each(|app| writeln!(out, "  {} stays in {from}, as {environment} does not run it", app.name()))?;
        writeln!(out, "Settings, placement, routes and secrets are those of {environment}.")?;
        plan.iter().try_for_each(|plan| write!(out, "{plan}"))
    }
}

#[derive(Debug, Clone, thiserror::Error)]
#[non_exhaustive]
pub enum Unpromotable {
    #[error("{0} is both the source and the target of the promotion. Name two environments")]
    Itself(Name),
    #[error("the promotion was planned for the backend {0}")]
    Backend(Name),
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
    Schema,
    #[error("a promoted app needs it, and it does not run there yet. Name it too, so that its tested release goes along")]
    Unstarted,
}

impl From<Unpromotable> for DeploymentError {
    fn from(error: Unpromotable) -> Self { Self::foreign(FailureClass::Refused, error) }
}

struct Choice {
    state: Snapshot,
    apps: BTreeMap<Id<{ Kind::App }>, Promoted>,
    staying: Apps,
    releases: BTreeMap<Name, Release>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn plan(run: &Run, document: &Document, (from, environment): (&Name, &Name), apps: &Apps, host: &Host) -> Result<Promotion, DeploymentError> {
    let Choice { state, apps, staying, releases } = chosen(run, document, (from, environment), apps, host).await?;
    let intended = carrying(run, document, (environment, &state), releases.clone(), host).await?;
    let mut plan = Proposal::planned(run, &intended, &apps.keys().cloned().collect(), host, Review::Capture).await?.into_report();
    let reviewed = plan.executable.take().map(|Kept(executable)| executable);
    Ok(Promotion {
        backend: document.backend.clone(),
        from: from.clone(),
        environment: environment.clone(),
        apps,
        staying,
        releases: Kept(releases),
        reviewed: Kept(reviewed),
        plan: Some(Box::new(plan)),
    })
}

pub(crate) async fn intended<'definition>(
    run: &Run,
    document: &'definition Document,
    (from, environment): (&Name, &Name),
    apps: &Apps,
    host: &Host,
) -> Result<(Intended<'definition>, BTreeMap<Id<{ Kind::App }>, Promoted>), DeploymentError> {
    let Choice { state, apps, releases, .. } = chosen(run, document, (from, environment), apps, host).await?;
    Ok((carrying(run, document, (environment, &state), releases, host).await?, apps))
}

pub(crate) fn changed_schemas(promoted: &BTreeMap<Name, Release>, declared: impl Iterator<Item = Schema>) -> impl Iterator<Item = DeploymentError> {
    let release = |database: &Address| promoted.get(database.root().try_as_app_ref()?);
    let changed = declared.filter(move |schema| release(&schema.owner).is_some_and(|release| release.contents.schema(&schema.owner) != Some(schema.digest.as_str())));
    changed.map(|schema| DeploymentError::from(Unpromotable::Schema).at(schema.owner))
}

async fn chosen(run: &Run, document: &Document, (from, environment): (&Name, &Name), apps: &Apps, host: &Host) -> Result<Choice, DeploymentError> {
    (from != environment).ok_or_else(|| Unpromotable::Itself(from.clone()))?;
    let named = target::environment(document, environment)?;
    let (source, state) = join(recorded(run, document, from, host), recorded(run, document, environment, host)).await;
    let (source, state) = both(source, state)?;
    let runs = |app: &Id<{ Kind::App }>| named.runs(app) && document.app(app.name()).is_some();
    let released = source.apps().filter(|(_, record)| !record.is_vacant()).map(|(app, _)| app);
    let (chosen, staying) = if apps.is_empty() { released.partition::<Apps, _>(runs) } else { (apps.clone(), Apps::new()) };
    let undeclared = || Unpromotable::Undeclared { environment: environment.clone() };
    let choosing = chosen.iter().map(|app| (app, runs(app).ok_or_else(undeclared).and_then(|()| tested(&source, from, app))));
    let releases = DeploymentError::collected(choosing.map(|(app, tested)| tested.map_err(|error| DeploymentError::from(error).at(app))))?;
    (!releases.is_empty()).ok_or_else(|| Unpromotable::Nothing { from: from.clone(), environment: environment.clone() })?;
    let running = state.running();
    let apps = iter::zip(&chosen, &releases).map(|(app, (release, _))| (app.clone(), Promoted { release: *release, replaces: running.get(app).copied() })).collect();
    let releases = iter::zip(&chosen, releases).map(|(app, (_, release))| (app.name().clone(), release)).collect();
    Ok(Choice { state, apps, staying, releases })
}

async fn carrying<'definition>(
    run: &Run,
    document: &'definition Document,
    (environment, state): (&Name, &Snapshot),
    promoted: BTreeMap<Name, Release>,
    host: &Host,
) -> Result<Intended<'definition>, DeploymentError> {
    let apps = document.apps.iter().map(|app| promoted.get(app.id.name()).map_or_else(|| app.clone(), |release| governed(&release.contents.app, document, state)));
    let composed = Document { apps: apps.collect(), ..document.clone() }.compile()?.into_document();
    let Intended { document, environment, releases, staying, users, .. } = Intended::read(run, &composed, environment, host).await?;
    Ok(Intended { document: Cow::Owned(document.into_owned()), environment, releases, promoted, staying, users })
}

fn tested(state: &Snapshot, from: &Name, app: &Id<{ Kind::App }>) -> Result<(Uuid, Release), Unpromotable> {
    let unreleased = || Unpromotable::Unreleased { from: from.clone() };
    let record = state.record(&Address::from(app).child(Segment::Release)).ok_or_else(unreleased)?;
    record.open().map_or(Ok(()), |_| Err(Unpromotable::Unfinished { from: from.clone() }))?;
    let (request, release) = record.current.as_ref().and_then(|request| Some((request.id, Release::read(request)?))).ok_or_else(unreleased)?;
    let is_stored = matches!(release.contents.app.source, Source::Image(_)) || release.contents.repository.is_some();
    is_stored.then_some((request, release)).ok_or_else(|| Unpromotable::Unpublished { from: from.clone() })
}
