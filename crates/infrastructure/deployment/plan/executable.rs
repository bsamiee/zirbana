use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use oci_spec::image::Digest;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use serde_with::{base64::Base64, serde_as};
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::{errors::grouped, names::Name};
use zirbana_postgres::schema::Reviewed;
use zirbana_postgres::schema::changes::{Changes, Lock};
use zirbana_provisioning::graph::{Action, Change, DataEffect, Graph, Reason};
use zirbana_provisioning::outputs::Exposed;
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{KeyFault, Scope, StateFailure};

use super::Apps;
use crate::DeploymentError;
use crate::changes::changed_fields;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::plan::graph::Assignment;
use crate::services::postgres::schemas::SchemaInputs;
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
    graph: Graph<Address, Value>,
    #[serde_as(as = "BTreeMap<_, Arc<BTreeMap<_, Base64>>>")]
    sql: BTreeMap<PathBuf, Arc<BTreeMap<PathBuf, Vec<u8>>>>,
}

impl Executable {
    pub(super) async fn capture(
        assignment: &Assignment<'_>,
        graph: &Graph<Address, Value>,
        schemas: &SchemaInputs,
        basis: Basis,
        state: &Snapshot,
        key: SecretString,
    ) -> Result<Self, DeploymentError> {
        let (document, host) = (assignment.operator.document, assignment.operator.host);
        graph
            .changes()
            .find(|change| unresolved_schema(change))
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
        })
    }

    pub(super) fn files(&self, folder: &Path) -> Option<Arc<BTreeMap<PathBuf, Vec<u8>>>> { self.sql.get(folder).cloned() }

    pub(super) fn capture_of(&self, app: &Name) -> Option<Digest> {
        let artifacts = Address::from(Segment::App(app.clone())).child(Segment::Artifacts);
        self.graph.iter().find(|change| change.address == artifacts)?.work.get("source")?.as_str()?.parse().ok()
    }

    pub(crate) fn review_basis(&self) -> Result<ReviewedRelease, DeploymentError> { Ok(ReviewedRelease { fingerprint: Fingerprint::of(self)?, scope: self.basis.scope.clone() }) }

    pub(crate) fn approval(&self, source: &impl Serialize) -> Result<Fingerprint, DeploymentError> {
        let Self { backend, environment, apps, engine, definition, revision: _, basis, placed, key: _, graph, sql: _ } = self;
        Ok(Fingerprint::of(&(source, backend, environment, apps, engine, definition, basis, placed, by_address(graph)))?)
    }

    fn stale(&self, reason: impl core::fmt::Display) -> DeploymentError { DeploymentError::Stale { environment: self.environment.clone(), reason: reason.to_string() } }

    pub(super) async fn admit(&self, document: &Document, host: &Host, state: &Snapshot) -> Result<(), DeploymentError> {
        let definition = state.key().or_else(|| self.key.clone()).map(|key| definition(&key, document)).transpose()?;
        (self.backend == document.backend && definition == Some(self.definition)).ok_or_else(|| self.stale("the backend definition changed"))?;
        (self.engine == host.engine.release_identity().await?).ok_or_else(|| self.stale("the engine release changed"))
    }

    pub(super) fn compare(&self, proposed: Option<(&Graph<Address, Value>, &Scope)>, state: &Snapshot) -> Result<Basis, DeploymentError> {
        let Basis { scope: reviewed_scope, moves, .. } = &self.basis;
        let live = proposed.map(|(graph, _)| graph);
        state.unreviewed_move(moves).map_or(Ok(()), |address| Err(self.stale(format_args!("{address} now needs to move"))))?;
        if let Some((_, scope)) = proposed {
            let expanded = scope.write.iter().find(|address| !reviewed_scope.writes(*address)).or_else(|| scope.read.iter().find(|address| !reviewed_scope.covers(*address)));
            expanded.map_or(Ok(()), |address| Err(self.stale(format_args!("{address} now falls outside the reviewed scope"))))?;
        }
        let progress = state.progress(self.revision);
        let review = self.review_basis()?;
        if let Some(held) = state.deployment(self.revision.id) {
            (!matches!(progress, Progress::Unstarted)).ok_or_else(|| self.stale("another release superseded this one"))?;
            (held.reviewed.as_ref() == Some(&review)).ok_or_else(|| self.stale("the saved plan changed since the release began"))?;
        }
        let current = Basis::of(state, reviewed_scope.clone())?;
        let reviewed = by_address(&self.graph);
        let rebinds = |now: &Change<Address, Value>| {
            let saved = reviewed.get(&now.address);
            match now.address.segments() {
                [Segment::Machine(_), Segment::Runtime] => saved.and_then(|held| held.work.get("engine")).filter(|id| !id.is_null()).is_some_and(|id| now.work.get("engine") != Some(id)),
                [Segment::App(_), Segment::Artifacts | Segment::Release | Segment::Process(_)]
                | [Segment::Container(_) | Segment::Machine(_)]
                | [.., Segment::Daemon(_) | Segment::Database(_)]
                | [Segment::Instance(_), Segment::Runtime] => saved.is_none_or(|saved| !restates(&now.work, saved)),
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
                unreviewed.map(|change| change.address.clone()).or_else(|| altered().find(|address| !advances(address)).cloned())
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
        let pending = !matches!(state.progress(self.revision), Progress::Applied(_));
        let reviewed = |address: &Address| pending && self.graph.changes().any(|change| &change.address == address && change.action == Action::Update && self.basis.scope.writes(address));
        scope.iter().find(|address| !reviewed(address)).map_or(Ok(()), |address| Err(self.stale(format_args!("{address} now needs to admit operators"))))?;
        self.compare(None, state)
    }

    pub(super) fn bind_schemas(&self, graph: Option<&Graph<Address, Value>>, schemas: &mut SchemaInputs) -> Result<(), DeploymentError> {
        let selected = by_address(graph.unwrap_or(&self.graph));
        schemas.review(|address| {
            selected
                .get(address)
                .filter(|change| schema(change).is_none_or(|observed| observed.get("follows").is_none()))
                .map(|change| match schema(change) {
                    _ if unresolved_schema(change) => Err(self.stale(format_args!("{address} has no reviewed schema changes"))),
                    Some(observed) if observed.get("steps").is_some() => Ok(Reviewed::Changes {
                        creating: change.action == Action::Create,
                        changes: Arc::new(Changes::deserialize(observed)?),
                        locks: Vec::<Lock>::deserialize(&observed["locks"])?.into(),
                    }),
                    Some(schema) if schema.get("first").is_some_and(Value::is_array) => Ok(Reviewed::Initial),
                    _ => Ok(Reviewed::Changes { creating: false, changes: Arc::default(), locks: Arc::default() }),
                })
                .transpose()
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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

fn by_address(graph: &Graph<Address, Value>) -> BTreeMap<&Address, &Change<Address, Value>> { graph.iter().map(|change| (&change.address, change)).collect() }

fn is_left(now: &Change<Address, Value>, saved: &Change<Address, Value>, opened: bool) -> bool {
    let continuing = matches!((saved.action, now.action, &now.reason), (Action::Create | Action::Adopt | Action::Read, Action::Update | Action::Read, Reason::Unfinished | Reason::Unrecorded));
    let same_reason = match (&saved.reason, &now.reason) {
        (Reason::Declared(reviewed), Reason::Declared(remaining)) | (Reason::Drifted(reviewed), Reason::Drifted(remaining)) => remaining.is_subset(reviewed),
        (_, Reason::Declared(fields)) => fields.iter().all(|field| learned(saved, field)),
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
        && now.outputs == saved.outputs
        && now.within == saved.within
        && (now.interruption <= saved.interruption || continuing && saved.action == Action::Create)
        && data
        && price
        && same_reason
        && restates(&now.work, saved)
        && observation_left(now, saved)
}

fn is_opening(address: &Address) -> bool { matches!(address.segments(), [Segment::Network(_), Segment::Ingress]) }

fn learned(saved: &Change<Address, Value>, field: &str) -> bool {
    saved.work.get(field).is_some_and(Value::is_null)
        && matches!((saved.address.segments(), field), ([.., Segment::Daemon(_)], "platform") | ([Segment::Instance(_), Segment::Runtime], "major") | ([Segment::Machine(_)], "hostKey"))
}

fn restates(work: &Value, saved: &Change<Address, Value>) -> bool {
    changed_fields(&saved.work, work).iter().all(|field| learned(saved, field) && work.get(field).is_some_and(|value| !value.is_null()))
}

fn schema(change: &Change<Address, Value>) -> Option<&Value> { change.observed.as_ref()?.get("schema") }

fn unresolved_schema(change: &Change<Address, Value>) -> bool {
    change.work.get("schema").is_some_and(Value::is_string) && change.observed.as_ref().is_some_and(|held| held.get("unresolved").is_some())
        || schema(change).is_some_and(|held| held.get("unresolved").is_some() || held.pointer("/locks/unresolved").is_some())
}

fn observation_left(now: &Change<Address, Value>, saved: &Change<Address, Value>) -> bool {
    if now.observed == saved.observed {
        return true;
    }
    let Some((current, original)) = now.observed.as_ref().zip(saved.observed.as_ref()) else { return false };
    let Some((remaining, reviewed)) = current.get("schema").zip(original.get("schema")) else { return false };
    let changed = changed_fields(current, original);
    changed.iter().all(|field| field == "schema")
        && (remaining.get("settled") == Some(&Value::Bool(true))
            || reviewed.get("first").is_some_and(Value::is_array) && reviewed.get("first") == remaining.get("first")
            || reviewed.get("target").is_some_and(|target| remaining.get("target") == Some(target)))
}
