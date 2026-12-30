use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_with::{base64::Base64, serde_as};
use uuid::Uuid;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::{errors::grouped, names::Name};
use zirbana_postgres::schema::execution::Review;
use zirbana_provisioning::graph::{Action, Change, DataEffect, Graph, Reason};
use zirbana_provisioning::outputs::Exposed;
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{KeyFault, Scope, StateFailure};

use super::Apps;
use crate::DeploymentError;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::plan::graph::Assignment;
use crate::services::postgres::schemas::SchemaInputs;
use crate::state::plans::{PlannedImage, SavedPlan};
use crate::state::release::BuildInputs;
use crate::state::work::databases::{Database, Endpoint};
use crate::state::work::observed::{Observed, Schema};
use crate::state::work::workloads::Artifacts;
use crate::state::work::{Infrastructure, Work};
use crate::state::{Basis, Progress, ReviewedRelease, Snapshot, differing, sealed};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Executable {
    backend: Name,
    pub(crate) environment: Name,
    pub(crate) apps: Apps,
    engine: String,
    definition: Fingerprint,
    pub(crate) revision: Revision,
    basis: Basis,
    pub(crate) placed: BTreeMap<Address, BTreeMap<Id<{ Kind::Machine }>, usize>>,
    #[serde_as(serialize_as = "Option<Exposed>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) key: Option<SecretString>,
    graph: Graph<Infrastructure>,
    #[serde_as(as = "BTreeMap<_, Arc<BTreeMap<_, Base64>>>")]
    sql: BTreeMap<PathBuf, Arc<BTreeMap<PathBuf, Vec<u8>>>>,
    images: BTreeMap<Name, PlannedImage>,
}

impl Executable {
    pub(super) async fn capture(
        assignment: &Assignment<'_>,
        graph: &Graph<Infrastructure>,
        schemas: &SchemaInputs,
        basis: Basis,
        (state, images): (&Snapshot, BTreeMap<Name, PlannedImage>),
        key: SecretString,
    ) -> Result<Self, DeploymentError> {
        let (document, host) = (assignment.operator.document, assignment.operator.host);
        graph
            .changes()
            .find(|change| is_unresolved(change))
            .map_or(Ok(()), |change| Err(DeploymentError::Stale { environment: assignment.named.id.name().clone(), reason: format!("{} has no reviewed schema changes", change.address) }))?;
        let placed = assignment.placement.allocations().map(|held| (held.workload.clone(), [(held.machine.clone(), held.copies)]));
        Ok(Self {
            backend: document.backend.clone(),
            environment: assignment.named.id.name().clone(),
            apps: assignment.apps.clone(),
            engine: host.engine.release_identity().await?,
            definition: definition(&key, document)?,
            revision: Revision::new(host.started),
            basis,
            placed: grouped(placed),
            key: state.key().is_none().then_some(key),
            graph: Graph::new(graph.iter().cloned(), [])?,
            sql: schemas.folders(),
            images,
        })
    }

    pub(super) fn files(&self, folder: &Path) -> Option<Arc<BTreeMap<PathBuf, Vec<u8>>>> { self.sql.get(folder).cloned() }

    pub(super) fn inputs_of(&self, app: &Name) -> Option<&BuildInputs> {
        let artifacts = Address::from(Segment::App(app.clone())).child(Segment::Artifacts);
        match &self.graph.iter().find(|change| change.address == artifacts)?.work {
            Work::Artifacts(Artifacts::Captured(inputs)) => Some(inputs),
            _ => None,
        }
    }

    pub(crate) fn review_basis(&self) -> Result<ReviewedRelease, DeploymentError> { Ok(ReviewedRelease { fingerprint: Fingerprint::of(self)?, scope: self.basis.scope.clone() }) }

    pub(crate) fn approval(&self, source: &impl Serialize) -> Result<Fingerprint, DeploymentError> {
        let Self { backend, environment, apps, engine, definition, revision: _, basis, placed, key: _, graph, sql: _, images: _ } = self;
        Ok(Fingerprint::of(&(source, backend, environment, apps, engine, definition, basis, placed, by_address(graph)))?)
    }

    fn stale(&self, reason: impl core::fmt::Display) -> DeploymentError { DeploymentError::Stale { environment: self.environment.clone(), reason: reason.to_string() } }

    pub(super) async fn admit(&self, document: &Document, host: &Host, state: &Snapshot) -> Result<(), DeploymentError> {
        let definition = state.key().or_else(|| self.key.clone()).map(|key| definition(&key, document)).transpose()?;
        (self.backend == document.backend && definition == Some(self.definition)).ok_or_else(|| self.stale("the backend definition changed"))?;
        (self.engine == host.engine.release_identity().await?).ok_or_else(|| self.stale("the engine release changed"))
    }

    pub(super) fn compare(&self, proposed: Option<(&Graph<Infrastructure>, &Scope)>, state: &Snapshot) -> Result<Basis, DeploymentError> {
        let Basis { scope: reviewed_scope, moves, .. } = &self.basis;
        let live = proposed.map(|(graph, _)| graph);
        state.unreviewed_move(moves).map_or(Ok(()), |address| Err(self.stale(format_args!("{address} now needs to move"))))?;
        if let Some((_, scope)) = proposed {
            scope.excess(reviewed_scope).map_or(Ok(()), |address| Err(self.stale(format_args!("{address} now falls outside the reviewed scope"))))?;
        }
        let progress = state.releases.progress(self.revision);
        let review = self.review_basis()?;
        if let Some(held) = state.releases.find(self.revision.id) {
            (!matches!(progress, Progress::Unstarted)).ok_or_else(|| self.stale("another release superseded this one"))?;
            (held.reviewed.as_ref() == Some(&review)).ok_or_else(|| self.stale("the saved plan changed since the release began"))?;
        }
        let current = Basis::of(state, reviewed_scope.clone())?;
        let reviewed = by_address(&self.graph);
        let rebinds = |now: &Change<Infrastructure>| {
            let saved = reviewed.get(&now.address).map(|saved| &saved.work);
            match (&now.work, saved) {
                (Work::Runtime(current), Some(Work::Runtime(prior))) => prior.engine.id().is_some_and(|id| current.engine.id() != Some(id)),
                (
                    work @ (Work::Artifacts(_)
                    | Work::Container(_)
                    | Work::Daemon(_)
                    | Work::Database(_)
                    | Work::Duty(_)
                    | Work::Endpoint(_)
                    | Work::HostedServer(_)
                    | Work::Login(_)
                    | Work::Machine(_)
                    | Work::Process(_)
                    | Work::Release(_)
                    | Work::Server(_)),
                    saved,
                ) => saved.is_none_or(|saved| !work.completes(saved)),
                _ => false,
            }
        };
        let ours = |address: &Address| reviewed_scope.writes(address) && state.changed_by(address) == Some(review.fingerprint);
        let admitted = self.graph.changes().any(|change| is_opening(&change.address) && ours(&change.address));
        let altered = || self.basis.changed(&current);
        let changed = match progress {
            Progress::Unstarted if !admitted => live.and_then(|live| differing(&by_address(live), &reviewed).next().map(|address| (**address).clone())).or_else(|| altered().next().cloned()),
            Progress::Unstarted | Progress::Pending => {
                let unreviewed = live.and_then(|live| {
                    let active = live.changes().map(|change| &change.address).collect::<BTreeSet<_>>();
                    live.iter().find(|now| {
                        rebinds(now)
                            || now.action.is_change()
                                && reviewed.get(&now.address).is_none_or(|saved| {
                                    let completed = state.record(&now.address).and_then(|held| held.current.as_ref()).filter(|held| held.release == Some(self.revision.id));
                                    let repeated = completed.is_some() && matches!(now.reason, Reason::Drifted(_) | Reason::Missing | Reason::Unrecorded);
                                    let opened = is_opening(&now.address) && ours(&now.address) && completed.is_some_and(|held| held.dependencies.is_empty()) && now.dependencies == saved.dependencies;
                                    let remains = |address: &&Address| active.contains(address);
                                    let ordered = now.references == saved.references
                                        && now.dependencies.keys().filter(remains).eq(saved.dependencies.keys().filter(remains))
                                        && now.after.iter().filter(remains).eq(saved.after.iter().filter(remains));
                                    repeated || !ordered || !is_left(now, saved, opened)
                                })
                    })
                });
                let removed = self.graph.changes().filter(|change| change.action == Action::Remove && ours(&change.address));
                let removed = removed.filter(|change| state.record(&change.address).is_some_and(|held| held.removed().is_some())).map(|change| &change.address).collect::<Vec<_>>();
                let advances = |address: &Address| ours(address) || !current.parts.contains_key(address) && removed.iter().any(|owner| owner.contains(address));
                unreviewed.map(|change| change.address.clone()).or_else(|| altered().find(|address| address.kind() != Kind::Order && !advances(address)).cloned())
            }
            Progress::Applied(release) =>
                live.and_then(|live| live.iter().find(|now| now.action.is_change() || rebinds(now))).map(|now| &now.address).or_else(|| differing(&release.basis, &current.parts).next()).cloned(),
        };
        changed.map_or(Ok(current), |address| {
            let reason = live.and_then(|live| live.changes().find(|now| now.address == address));
            Err(self.stale(match reason {
                Some(now) => format!("{address} changed after the review, as {}", now.reason),
                None => format!("{address} changed after the review"),
            }))
        })
    }

    pub(crate) fn opening(&self, scope: &BTreeSet<Address>, state: &Snapshot) -> Result<Basis, DeploymentError> {
        let pending = !matches!(state.releases.progress(self.revision), Progress::Applied(_));
        let reviewed = |address: &Address| pending && self.graph.changes().any(|change| &change.address == address && change.action == Action::Update && self.basis.scope.writes(address));
        scope.iter().find(|address| !reviewed(address)).map_or(Ok(()), |address| Err(self.stale(format_args!("{address} now needs to admit operators"))))?;
        self.compare(None, state)
    }

    pub(super) fn bind_schemas(&self, graph: Option<&Graph<Infrastructure>>, schemas: &mut SchemaInputs) -> Result<(), DeploymentError> {
        let selected = by_address(graph.unwrap_or(&self.graph));
        schemas.review(|address| {
            let Some(change) = selected.get(address) else { return Ok(None) };
            match change.observed.as_ref().and_then(Observed::schema) {
                Some(Schema::Follows(_)) => Ok(None),
                _ if is_unresolved(change) => Err(self.stale(format_args!("{address} has no reviewed schema changes"))),
                Some(Schema::Changes { change: schema, .. }) => Ok(Some(schema.review(change.action == Action::Create && matches!(change.work, Work::Database(_))))),
                Some(Schema::First(_)) => Ok(Some(Review::Files)),
                Some(Schema::Unresolved { .. } | Schema::Settled) | None => Ok(Some(Review::Changes { is_new: false, steps: Box::default(), effects: Vec::new() })),
            }
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Executable {
    pub(crate) async fn record(&self, run: &Run, operator: &Operator<'_>, releases: BTreeSet<Uuid>) -> Result<(), DeploymentError> {
        let environment = operator.name();
        let saved = operator.host.claimant(format_args!("save a plan for {environment}"));
        let copied = self.graph.iter().filter_map(|change| match &change.work {
            Work::Artifacts(Artifacts::Copy { from, inputs }) => Some((change.address.root().try_as_app_ref()?.clone(), PlannedImage::copied(from, inputs)?)),
            _ => None,
        });
        let images = self.images.clone().into_iter().chain(copied).collect();
        let plan = SavedPlan { saved, revision: self.revision, fingerprint: self.review_basis()?.fingerprint, basis: self.basis.clone(), images, releases };
        run.bounded(async || {
            let store = operator.store().await?;
            Box::pin(plan.save(&store.environment(&environment), &store.read(&environment).await?, run.interrupted())).await
        })
        .await
    }
}

pub(crate) async fn seal(run: &Run, operator: &Operator<'_>, contents: &impl Serialize) -> Result<Option<Vec<u8>>, DeploymentError> {
    let readers = run.bounded(async || Ok::<_, DeploymentError>(operator.store().await?.environment(&operator.name()).readers().await?)).await?;
    readers.map(|readers| Ok(readers.seal(&serde_json::to_vec(contents)?)?)).transpose()
}

pub(crate) async fn unseal<T: DeserializeOwned>(run: &Run, operator: &Operator<'_>, contents: &[u8]) -> Result<T, DeploymentError> {
    let environment = run.bounded(async || Ok::<_, DeploymentError>(operator.store().await?.environment(&operator.name()))).await?;
    let key = environment.key.as_deref().ok_or(StateFailure::Key(KeyFault::Missing))?;
    Ok(zirbana::decoding::read(key.open(contents)?.expose_secret())?)
}

fn definition(key: &SecretString, document: &Document) -> Result<Fingerprint, serde_json::Error> {
    let mut intended = document.clone();
    intended.state = None;
    intended.secrets.state = None;
    intended.environments.iter_mut().for_each(|environment| environment.secrets.state = None);
    sealed(key, &intended)
}

fn by_address(graph: &Graph<Infrastructure>) -> BTreeMap<&Address, &Change<Infrastructure>> { graph.iter().map(|change| (&change.address, change)).collect() }

fn is_left(now: &Change<Infrastructure>, saved: &Change<Infrastructure>, opened: bool) -> bool {
    let is_completed = now.work.completes(&saved.work);
    let continuing = matches!((saved.action, now.action, &now.reason), (Action::Create | Action::Adopt | Action::Read, Action::Update | Action::Read, Reason::Unfinished | Reason::Unrecorded));
    let same_reason = match (&saved.reason, &now.reason) {
        (Reason::Declared(reviewed), Reason::Declared(remaining)) | (Reason::Drifted(reviewed), Reason::Drifted(remaining)) => remaining.is_subset(reviewed),
        (_, Reason::Declared(_)) => is_completed,
        (_, Reason::Drifted(_)) => false,
        (_, Reason::Standing) if opened => true,
        (_, Reason::Unfinished) => true,
        _ => continuing || now.reason == saved.reason,
    };
    let data = now.data == saved.data || matches!(now.data, DataEffect::None | DataEffect::Retained);
    let price = match (&now.cost, &saved.cost) {
        (Some(now), Some(held)) => {
            let mut reviewed = held.iter();
            now.iter().all(|charge| reviewed.any(|known| known == charge))
        }
        (Some(now), None) => now.is_empty(),
        (None, _) => saved.cost.is_none(),
    };
    saved.action.is_change()
        && (saved.action == now.action || continuing)
        && now.recorded == saved.recorded
        && now.part_of == saved.part_of
        && now.scope == saved.scope
        && now.protected == saved.protected
        && now.inputs == saved.inputs
        && now.within == saved.within
        && (now.interruption <= saved.interruption || continuing && saved.action == Action::Create)
        && data
        && price
        && same_reason
        && is_completed
        && match (&now.observed, &saved.observed) {
            (Some(current), Some(reviewed)) => current.remains_of(reviewed),
            (current, reviewed) => current == reviewed,
        }
}

fn is_opening(address: &Address) -> bool { matches!(address.segments(), [Segment::Network(_), Segment::Ingress]) }

fn is_unresolved(change: &Change<Infrastructure>) -> bool {
    match (&change.work, &change.observed) {
        (Work::Database(Database { schema: Some(_), .. }) | Work::Endpoint(Endpoint { declared: Some(_), .. }), Some(Observed::Unread { .. })) => true,
        (_, Some(observed)) => observed.schema().is_some_and(Schema::is_unresolved),
        (_, None) => false,
    }
}
