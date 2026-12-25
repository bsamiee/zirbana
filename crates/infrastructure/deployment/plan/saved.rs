use std::collections::BTreeMap;

use oci_spec::image::Digest;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::serde_as;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::project::{Document, Version};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_provisioning::execution::Exposed;
use zirbana_provisioning::graph::{Action, Change, Graph, Reason};
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::Scope;
use zirbana_state::records::{Fingerprint, Revision};

use super::{Apps, Review, environment, observe};
use crate::DeploymentError;
use crate::apply::graph::Assignment;
use crate::changes::fields;
use crate::host::{Host, Run};
use crate::release::{Contents, Running};
use crate::rollout::{Applied, Promotion};
use crate::state::{Progress, Snapshot, covered, differing, sealed};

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
    pub(super) revision: Revision,
    scope: Scope,
    basis: BTreeMap<Address, Fingerprint>,
    pub(crate) placed: BTreeMap<Address, BTreeMap<Id<{ Kind::Machine }>, usize>>,
    #[serde_as(serialize_as = "Option<Exposed>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) key: Option<SecretString>,
    graph: Graph<Address, Value>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Executable {
    pub(super) async fn capture(
        assignment: &Assignment<'_>,
        graph: &Graph<Address, Value>,
        (scope, basis): (&Scope, &BTreeMap<Address, Fingerprint>),
        state: &Snapshot,
        key: SecretString,
    ) -> Result<Self, DeploymentError> {
        let (document, host) = (assignment.operator.document, assignment.operator.host);
        let placed = assignment.placement.allocations().map(|held| (held.workload.clone(), [(held.machine.clone(), held.copies)]));
        Ok(Self {
            backend: document.backend.clone(),
            environment: assignment.named.id.name().clone(),
            apps: assignment.apps.clone(),
            engine: engine(host).await?,
            definition: sealed(&key, document)?,
            revision: Revision::new(host.started),
            scope: scope.clone(),
            basis: basis.clone(),
            placed: grouped(placed),
            key: state.key().is_none().then_some(key),
            graph: graph.clone(),
        })
    }

    pub async fn apply(&self, run: &Run, document: &Document, host: &Host) -> Result<Applied, DeploymentError> { self.resume(run, document, host, None, None).await }

    pub(crate) async fn resume(
        &self,
        run: &Run,
        document: &Document,
        host: &Host,
        restored: Option<&BTreeMap<Name, (Contents, Running)>>,
        promotion: Option<Promotion>,
    ) -> Result<Applied, DeploymentError> {
        let named = environment(document, &self.environment)?;
        let observed = run.observing(async || Box::pin(observe(run, document, named, (&self.apps, restored), host, Review::Execute(self))).await).await?;
        Box::pin(observed.apply_resolved(run, promotion)).await
    }

    pub(super) fn capture_of(&self, app: &Name) -> Option<Digest> {
        let artifacts = Address::from(Segment::App(app.clone())).child(Segment::Artifacts);
        self.graph.iter().find(|change| change.address == artifacts)?.work.get("source")?.as_str()?.parse().ok()
    }

    fn stale(&self, reason: impl core::fmt::Display) -> DeploymentError { DeploymentError::Stale { environment: self.environment.clone(), reason: reason.to_string() } }

    pub(super) async fn admit(&self, document: &Document, host: &Host, state: &Snapshot) -> Result<(), DeploymentError> {
        let definition = self.key.clone().or_else(|| state.key()).map(|key| sealed(&key, document)).transpose()?;
        (self.backend == document.backend && definition == Some(self.definition)).ok_or_else(|| self.stale("the backend definition changed"))?;
        (self.engine == engine(host).await?).ok_or_else(|| self.stale("the engine version changed"))
    }

    pub(super) fn compare(&self, live: Option<&Graph<Address, Value>>, state: &Snapshot) -> Result<(), DeploymentError> {
        let current = state.parts(&self.scope)?;
        let changed = match state.progress(self.revision) {
            Progress::Unstarted if !self.graph.changes().any(|saved| is_admitted(state.record(&saved.address), saved)) => {
                let altered = live.and_then(|live| {
                    let stated = [live, &self.graph].map(|graph| graph.iter().map(|change| (&change.address, (change.action, &change.reason, &change.work, change.basis, &change.observed))));
                    let [now, reviewed] = stated.map(Iterator::collect::<BTreeMap<_, _>>);
                    differing(&now, &reviewed, PartialEq::eq).next().copied()
                });
                altered.or_else(|| differing(&current, &self.basis, PartialEq::eq).next()).cloned()
            }
            Progress::Unstarted | Progress::Pending => {
                let is_reviewed = |now: &Change<Address, Value>| self.graph.iter().any(|saved| saved.address == now.address && is_left(now, saved));
                let is_kept = |saved: &Change<Address, Value>| current.get(&saved.address) == self.basis.get(&saved.address) || is_ours(state.record(&saved.address), saved);
                let unreviewed = live.and_then(|live| live.changes().find(|now| now.recorded && !is_reviewed(now)));
                unreviewed.or_else(|| self.graph.iter().find(|saved| saved.recorded && !is_kept(saved))).map(|change| change.address.clone())
            }
            Progress::Applied(release) => {
                let left = state.parts_of(&covered(&self.apps))?;
                live.and_then(|live| live.changes().next()).map(|now| &now.address).or_else(|| differing(&release.basis, &left, PartialEq::eq).next()).cloned()
            }
        };
        changed.map_or(Ok(()), |address| {
            let reason = live.and_then(|live| live.changes().find(|now| now.address == address)).map(|now| format!(", as {}", now.reason));
            Err(self.stale(format_args!("{address} changed after the review{}", reason.unwrap_or_default())))
        })
    }
}

fn is_left(now: &Change<Address, Value>, saved: &Change<Address, Value>) -> bool {
    let is_declared_since = !saved.recorded && matches!(now.reason, Reason::Declared(_));
    [saved.action, Action::Read, Action::Update].contains(&now.action)
        && !is_declared_since
        && restates(&now.work, saved)
        && statements(now).all(|statement| statements(saved).any(|reviewed| reviewed == statement))
}

fn is_ours(record: Option<&Record<Address>>, saved: &Change<Address, Value>) -> bool {
    let (standing, open) = (record.and_then(|record| record.standing.as_ref()), record.and_then(Record::open));
    let is_done = standing.map_or(saved.action == Action::Remove, |held| restates(&held.work, saved));
    (is_done || standing.map(|held| held.id) == saved.basis) && open.is_none_or(|open| open.receipt.is_none() || restates(&open.work, saved))
}

fn is_admitted(record: Option<&Record<Address>>, saved: &Change<Address, Value>) -> bool {
    let is_step = |held: &Request<Address>| (held.basis, held.action, &held.work) == (saved.basis, saved.action, &saved.work);
    matches!(saved.address.segments(), [Segment::Network(_), Segment::Ingress]) && record.is_some_and(|record| record.live().any(is_step))
}

fn restates(work: &Value, saved: &Change<Address, Value>) -> bool { fields(&saved.work, work).iter().all(|field| saved.work.get(field).is_some_and(Value::is_null)) }

fn statements(change: &Change<Address, Value>) -> impl Iterator<Item = &Value> {
    let observed = change.observed.as_ref();
    ["/schema/first", "/schema/statements"].into_iter().filter_map(move |list| observed?.pointer(list)?.as_array()).flatten()
}

async fn engine(host: &Host) -> Result<String, DeploymentError> {
    match Version::VERSION {
        version @ "0.0.0" => Ok(format!("{version}+{}", hex::encode(host.engine.digest().await?))),
        version => Ok(version.to_owned()),
    }
}
