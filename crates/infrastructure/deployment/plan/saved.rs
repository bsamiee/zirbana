use std::collections::BTreeMap;

use oci_spec::image::Digest;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::serde_as;
use zirbana::names::Name;
use zirbana::project::{Document, Version};
use zirbana::reference::{Address, Segment};
use zirbana_provisioning::execution::Exposed;
use zirbana_provisioning::graph::{Change, Graph, Reason};
use zirbana_state::records::{Fingerprint, Revision};

use super::{Apps, Proposal, Review, environment, observe};
use crate::DeploymentError;
use crate::apply::graph::Assignment;
use crate::host::{Host, Run};
use crate::rollout::Applied;
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Executable {
    backend: Name,
    pub(crate) environment: Name,
    apps: Apps,
    engine: String,
    definition: Fingerprint,
    pub(super) revision: Revision,
    basis: BTreeMap<Address, Fingerprint>,
    #[serde_as(serialize_as = "Option<Exposed>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) key: Option<SecretString>,
    graph: Graph<Address, Value>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Executable {
    pub(super) async fn capture(assignment: &Assignment<'_>, graph: &Graph<Address, Value>, basis: &BTreeMap<Address, Fingerprint>, key: Option<SecretString>) -> Result<Self, DeploymentError> {
        let (document, host) = (assignment.operator.document, assignment.operator.host);
        Ok(Self {
            backend: document.backend.clone(),
            environment: assignment.named.id.name().clone(),
            apps: assignment.apps.clone(),
            engine: engine(host).await?,
            definition: Fingerprint::of(document)?,
            revision: Revision::new(host.started),
            basis: basis.clone(),
            key,
            graph: graph.clone(),
        })
    }

    pub async fn apply(&self, run: &Run, document: &Document, host: &Host) -> Result<Applied, DeploymentError> {
        let named = environment(document, &self.environment)?;
        (self.backend == document.backend && self.definition == Fingerprint::of(document)?).ok_or_else(|| self.stale("the backend definition changed"))?;
        (self.engine == engine(host).await?).ok_or_else(|| self.stale("the engine version changed"))?;
        let Proposal { plan, deployment, .. } = run.bounded(async || Box::pin(observe(run, document, named, &self.apps, host, Review::Execute(self))).await).await?;
        match deployment {
            Some(deployment) if !plan.partial() => Box::pin(crate::apply::apply(run, plan, deployment, None)).await,
            _ => Err(DeploymentError::PartialPlan(Box::new(plan))),
        }
    }

    pub(super) fn capture_of(&self, app: &Name) -> Option<Digest> {
        let artifacts = Address::from(Segment::App(app.clone())).child(Segment::Artifacts);
        self.graph.iter().find(|change| change.address == artifacts)?.work.get("source")?.as_str()?.parse().ok()
    }

    fn stale(&self, reason: impl core::fmt::Display) -> DeploymentError { DeploymentError::Stale { environment: self.environment.clone(), reason: reason.to_string() } }

    pub(super) fn compare(&self, live: &Graph<Address, Value>, current: &BTreeMap<Address, Fingerprint>, state: &Snapshot) -> Result<(), DeploymentError> {
        let changed = |address: &dyn core::fmt::Display| Err(self.stale(format_args!("{address} changed after the review")));
        let known = live.iter().map(|change| (&change.address, change)).collect::<BTreeMap<_, _>>();
        let is_carried = |saved: &Change<Address, Value>| !saved.recorded || state.record(&saved.address).is_none_or(|record| self.graph.carries(&saved.address, record));
        let is_ours = |saved: &Change<Address, Value>| saved.recorded && state.record(&saved.address).is_some_and(|record| record.has_begun(saved));
        let has_begun = state.release(self.revision).is_some() || self.graph.changes().any(is_ours);
        let is_reviewed = |now: &Change<Address, Value>, saved: &Change<Address, Value>| now.observed == saved.observed || has_begun && is_within(now.observed.as_ref(), saved.observed.as_ref());
        let is_repeated = |now: &Change<Address, Value>, saved: &Change<Address, Value>| is_ours(saved) || now.action == saved.action && (now.basis == saved.basis || !saved.recorded);
        let holds = |saved: &Change<Address, Value>| match known.get(&saved.address).filter(|now| now.action.is_change() || !saved.action.is_change()) {
            None => !saved.action.is_change() || has_begun && is_carried(saved),
            Some(now) if now.reason == Reason::Unfinished => now.work == saved.work && is_carried(saved),
            Some(now) => now.work == saved.work && is_repeated(now, saved) && is_reviewed(now, saved),
        };
        if let Some(saved) = self.graph.iter().find(|saved| !holds(saved)) {
            return changed(&saved.address);
        }
        let is_listed = |address: &Address| self.graph.iter().any(|saved| saved.address == *address);
        if let Some(added) = live.changes().find(|change| !is_listed(&change.address)) {
            return changed(&added.address);
        }
        match current.keys().chain(self.basis.keys()).find(|part| !has_begun && current.get(*part) != self.basis.get(*part)) {
            Some(part) => changed(part),
            None => Ok(()),
        }
    }
}

fn is_within(now: Option<&Value>, saved: Option<&Value>) -> bool {
    match (now, saved) {
        (Some(Value::Object(now)), Some(Value::Object(saved))) => now.iter().all(|(name, value)| is_within(Some(value), saved.get(name))),
        (Some(Value::Array(now)), Some(Value::Array(saved))) => now.iter().all(|item| saved.contains(item)),
        (now, saved) => now.is_none() || now == saved,
    }
}

async fn engine(host: &Host) -> Result<String, DeploymentError> {
    match Version::VERSION {
        version @ "0.0.0" => Ok(format!("{version}+{}", hex::encode(host.engine.digest().await?))),
        version => Ok(version.to_owned()),
    }
}
