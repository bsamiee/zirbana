use core::num::NonZero;
use std::collections::BTreeMap;

use hmac_sha256::Hash;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana::environment::Scheduling;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Segment};
use zirbana::route::Visibility;
use zirbana_code_hosts::Commit;
use zirbana_placement::services::{Hosting, NativeNames};
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::Record;
use zirbana_state::StateFailure;
use zirbana_state::records::Fingerprint;

use super::DeliveryError;
use crate::DeploymentError;
use crate::accounts::requirements::Scope;
use crate::host::{Host, Run, released};
use crate::operator::Operator;
use crate::plan::{Apps, Proposal};
use crate::retirement::{self, Selection};
use crate::rollout::{Applied, Promotion};
use crate::state::{ClaimStore, Snapshot};

// --- [VALUES] --------------------------------------------------------------------------

const ACTIVE: &str = "active";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Preview {
    pub source: Commit,
    pub pull: NonZero<u64>,
    pub expires: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Active {
    pub template: Name,
    pub preview: Preview,
    pub declaration: Value,
}

pub(super) struct State {
    pub backend: Name,
    pub basis: Fingerprint,
    pub applied: Option<Commit>,
    pub previews: BTreeMap<NonZero<u64>, Active>,
    storage: ClaimStore,
    index: Name,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl State {
    pub(super) async fn read(run: &Run, document: &Document, environment: &Name, host: &Host, repository: NonZero<u64>) -> Result<Self, DeploymentError> {
        let index = Name::try_new(format!("previews-{}", namespace(repository, environment)))?;
        document.environment(&index).is_none().ok_or_else(|| DeliveryError::Conflict(index.clone()))?;
        let storage = Operator::open(run, document, Some(crate::plan::environment(document, environment)?), host, Scope::Access).await?.store().await?;
        let (release, recorded) = tokio::join!(storage.read(environment), storage.read(&index));
        let (release, previews) = (release?, active(&recorded?)?);
        Ok(Self { backend: document.backend.clone(), basis: release.basis()?, applied: release.applied().and_then(|applied| applied.source), previews, storage, index })
    }

    pub(super) async fn apply(&self, run: &Run, mut document: Document, production: &Name, host: &Host, staged: Active) -> Result<Applied, DeploymentError> {
        let Active { template, preview, .. } = &staged;
        let is_public = crate::plan::environment(&document, template)?.routes.iter().any(|route| route.visibility == Visibility::Public);
        let target = scope(&mut document, production, &staged)?;
        let address = Address::from(Segment::Environment(target.clone()));
        let entrance = is_public.then(|| Segment::Environment(template.clone()).into());
        let claiming = zirbana_state::Scope::write([address.clone()].into_iter().chain(entrance));
        let claim = self.storage.open(&self.index, claiming, &host.claimant(format_args!("preview {production}"))).await?;
        let applied = async {
            (Timestamp::now() < preview.expires).ok_or(DeliveryError::Expired(preview.expires))?;
            let (state, receipt) = (claim.state(), serde_json::to_value(&staged)?);
            let previews = active(&state)?;
            let current = previews.get(&preview.pull);
            (current == self.previews.get(&preview.pull)).ok_or(DeliveryError::Changed(preview.pull))?;
            if let Some(active) = current.filter(|active| active.template != *template) {
                let reason = format!("pull request {} has an active preview from template {}; retire it before switching templates", preview.pull, active.template);
                return Err(DeploymentError::Unsupported { target: template.clone(), reason });
            }
            let rival = previews.values().find(|active| is_public && active.template == *template && active.preview.pull != preview.pull);
            rival.map_or(Ok(()), |active| Err(DeliveryError::Gateway { template: template.clone(), pull: active.preview.pull }))?;
            if state.record(&address).and_then(Record::open).is_none_or(|request| request.receipt.as_ref() != Some(&receipt)) {
                claim.record(&address, |record| record.intend(Action::Create, Value::Null, receipt.clone())).await?;
            }
            let proposal = Proposal::prepare(run, &document, (&target, &Apps::new()), host).await?;
            let applied = Box::pin(proposal.apply(run, Some(Promotion { source: Some(preview.source), expected: None }))).await?;
            if applied.outcome.failures.is_empty() {
                let outputs = Outputs { values: BTreeMap::from([(ACTIVE.to_owned(), receipt)]), ..Outputs::default() };
                claim.record(&address, |record| record.complete(outputs)).await?;
            }
            Ok(applied)
        };
        let applied = Box::pin(applied).await;
        released(claim, applied).await
    }

    pub(super) async fn retire(&self, run: &Run, document: &Document, production: &Name, host: &Host, retiring: &Active) -> Result<Option<retirement::Applied>, DeploymentError> {
        document.environment(&self.index).is_none().ok_or_else(|| DeliveryError::Conflict(self.index.clone()))?;
        let mut retained = Document::decode(&serde_json::to_vec(&retiring.declaration)?).map_err(DeliveryError::Declaration)?;
        let target = scope(&mut retained, production, retiring)?;
        let address = Address::from(Segment::Environment(target.clone()));
        let claim = self.storage.open(&self.index, zirbana_state::Scope::write([&address]), &host.claimant(format_args!("retire preview {production}"))).await?;
        let removed = async {
            if active(&claim.state())?.get(&retiring.preview.pull) != Some(retiring) {
                return Ok(None);
            }
            let planned = retirement::plan(run, &retained, &target, host, Selection::Workloads).await?;
            let applied = Box::pin(planned.apply(run, &retained, host)).await?;
            if !applied.partial() {
                claim.update(|draft| Ok::<_, StateFailure>(draft.records.remove(&address))).await?;
            }
            Ok(Some(applied))
        };
        let removed = Box::pin(removed).await;
        released(claim, removed).await
    }
}

fn active(state: &Snapshot) -> Result<BTreeMap<NonZero<u64>, Active>, DeploymentError> {
    let held = state.records.values().filter_map(|record| record.open().and_then(|request| request.receipt.as_ref()).or_else(|| record.outputs()?.values.get(ACTIVE)));
    held.map(|held| Ok(serde_path_to_error::deserialize::<_, Active>(held).map(|active| (active.preview.pull, active))?)).collect()
}

fn scope(document: &mut Document, production: &Name, Active { template, preview, .. }: &Active) -> Result<Name, DeploymentError> {
    let original = crate::plan::environment(document, template)?;
    let placement = crate::plan::placement(document, original, &NativeNames::default())?;
    let is_zoned = || original.ingress.is_some() && original.routes.iter().all(|route| route.zone.as_ref().is_none_or(|zone| Some(zone) == original.zone.as_ref()));
    let is_isolated = original.scheduling == Scheduling::Machine
        && original.machines.iter().all(|machine| machine.uses_ssh() && !machine.capacity.launches())
        && original.assets().next().is_none()
        && original.retire_machines.is_empty()
        && original.networks.is_empty()
        && original.backup.is_none()
        && (placement.routes.is_empty() || is_zoned())
        && placement.resources.daemons.is_empty()
        && placement.resources.instances.iter().all(|instance| matches!(instance.placed.hosting, Hosting::Machine { .. }));
    is_isolated.ok_or_else(|| DeliveryError::Template(template.clone()))?;
    let secrets = original.secret_configuration().clone();
    let name = Name::try_new(format!("pr-{}-{}", preview.pull, namespace(preview.source.repository, production)))?;
    document.environment(&name).is_none().ok_or_else(|| DeliveryError::Conflict(name.clone()))?;
    let declared = document.environments.iter_mut().find(|held| held.id.name() == template).ok_or_else(|| DeliveryError::Template(template.clone()))?;
    (declared.id, declared.label, declared.secret_config) = (Id::try_from(name.clone())?, Some(name.clone()), Some(secrets));
    Ok(name)
}

fn namespace(repository: NonZero<u64>, production: &Name) -> String {
    let mut scope = Hash::new();
    scope.update(repository.get().to_be_bytes());
    scope.update(production.as_ref().as_bytes());
    hex::encode(&scope.finalize()[..16])
}
