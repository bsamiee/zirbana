use core::num::NonZero;
use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana::environment::Scheduling;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Segment};
use zirbana::route::Visibility;
use zirbana_placement::services::Hosting;
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::Record;
use zirbana_state::StateFailure;
use zirbana_state::records::Fingerprint;

use super::github::{Preview, preview_namespace};
use crate::DeploymentError;
use crate::accounts::requirements::Scope;
use crate::host::{Host, Run, released};
use crate::journal::{NativeReceipt, OperationTarget, ReleaseSource};
use crate::operator::Operator;
use crate::plan::Proposal;
use crate::retirement::{self, Selection};
use crate::rollout::{Applied, Promotion};
use crate::state::{ClaimStore, Snapshot};

// --- [VALUES] --------------------------------------------------------------------------

const ACTIVE: &str = "active";

// --- [RECORDS] -------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ActivePreview {
    pub(crate) template: Name,
    pub(crate) preview: Preview,
    declaration: Value,
}

#[derive(Debug)]
pub(crate) struct State {
    pub(crate) backend: Name,
    pub(crate) basis: Fingerprint,
    pub(crate) applied: Option<ReleaseSource>,
    pub(crate) previews: BTreeMap<NonZero<u64>, ActivePreview>,
    pub(crate) storage: ClaimStore,
}

#[derive(Debug, thiserror::Error)]
pub enum PreviewError {
    #[error("the preview environment {0} conflicts with an existing declaration")]
    Conflict(Name),
    #[error("preview template {0} requires existing hosts, project-scoped storage and container workloads")]
    Template(Name),
    #[error("the preview expired at {0}")]
    Expired(Timestamp),
    #[error("preview {0} changed after it was observed")]
    Changed(NonZero<u64>),
    #[error("preview gateway for template {template} already serves pull request {pull}")]
    Gateway { template: Name, pull: NonZero<u64> },
    #[error("could not read the retained preview definition")]
    Declaration(#[from] serde_path_to_error::Error<serde_json::Error>),
}

// --- [OBSERVATION] ---------------------------------------------------------------------

pub(crate) async fn state(run: &Run, document: &Document, environment: &Name, host: &Host, repository: NonZero<u64>) -> Result<State, DeploymentError> {
    let index = index(document, environment, repository)?;
    let storage = Operator::open(run, document, Some(crate::plan::environment(document, environment)?), host, Scope::Access).await?.store().await?;
    let (release, recorded) = tokio::join!(storage.read(environment), storage.read(&index));
    let (release, recorded) = (release?, recorded?);
    Ok(State { backend: document.backend.clone(), basis: release.basis()?, applied: applied_source(&release), previews: active(&recorded)?, storage })
}

fn applied_source(release: &Snapshot) -> Option<ReleaseSource> {
    crate::release::lineage(release, release.applied()?.revision).find_map(|revision| {
        release.journal().for_revision(revision).filter(|(id, _)| id.target == OperationTarget::Release).flat_map(|(_, operation)| operation.receipts()).find_map(|receipt| match receipt {
            NativeReceipt::ReleaseSource(source) => Some(*source),
            _ => None,
        })
    })
}

fn active(state: &Snapshot) -> Result<BTreeMap<NonZero<u64>, ActivePreview>, DeploymentError> {
    let held = state.records.values().filter_map(|record| record.open().and_then(|request| request.receipt.as_ref()).or_else(|| record.outputs()?.values.get(ACTIVE)));
    held.map(|held| serde_path_to_error::deserialize::<_, ActivePreview>(held).map(|active| (active.preview.pull, active)).map_err(DeploymentError::from)).collect()
}

// --- [DEPLOYMENT] ----------------------------------------------------------------------

pub(crate) async fn apply_preview(
    run: &Run,
    (mut document, declaration): (Document, Value),
    (environment, storage): (&Name, &ClaimStore),
    host: &Host,
    template: &Name,
    preview: Preview,
    basis: Option<&ActivePreview>,
) -> Result<Applied, DeploymentError> {
    let expires = preview.expires;
    let index = index(&document, environment, preview.source.repository)?;
    let claim = storage.open(&index, &host.claimant(format_args!("preview {environment}"))).await?;
    let result = Box::pin(async {
        let now = Timestamp::now();
        (now < expires).ok_or(PreviewError::Expired(expires))?;
        let state = claim.state();
        let previews = active(&state)?;
        let current = previews.get(&preview.pull);
        (current == basis).ok_or(PreviewError::Changed(preview.pull))?;
        if let Some(active) = current.filter(|active| active.template != *template) {
            let reason = format!("pull request {} has an active preview from template {}; retire it before switching templates", preview.pull, active.template);
            return Err(DeploymentError::Unsupported { target: template.clone(), reason });
        }
        if crate::plan::environment(&document, template)?.routes.iter().any(|route| route.visibility == Visibility::Public)
            && let Some(active) = previews.values().find(|active| active.template == *template && active.preview.pull != preview.pull)
        {
            return Err(PreviewError::Gateway { template: template.clone(), pull: active.preview.pull }.into());
        }
        let staged = serde_json::to_value(ActivePreview { template: template.clone(), preview, declaration })?;
        let target = scope(&mut document, environment, template, preview)?;
        let address = Address::from(Segment::Environment(target.clone()));
        let is_staged = state.record(&address).and_then(Record::open).is_some_and(|request| request.receipt.as_ref() == Some(&staged));
        if !is_staged {
            claim.record(&address, |record| record.intend(Action::Create, Value::Null, staged.clone())).await?;
        }
        let applied = Box::pin(Proposal::prepare(run, &document, &target, host).await?.apply(run, Some(Promotion { source: preview.source, expected: None }))).await?;
        if applied.outcome.failures.is_empty() {
            let outputs = Outputs { values: BTreeMap::from([(ACTIVE.to_owned(), staged)]), ..Outputs::default() };
            claim.record(&address, |record| record.complete(outputs)).await?;
        }
        Ok(applied)
    })
    .await;
    released(claim, result).await
}

pub(crate) async fn retire_preview(
    run: &Run,
    document: &Document,
    (environment, storage): (&Name, &ClaimStore),
    host: &Host,
    retiring: &ActivePreview,
) -> Result<Option<retirement::Applied>, DeploymentError> {
    let index = index(document, environment, retiring.preview.source.repository)?;
    let claim = storage.open(&index, &host.claimant(format_args!("retire preview {environment}"))).await?;
    let result = async {
        if active(&claim.state())?.get(&retiring.preview.pull) != Some(retiring) {
            return Ok(None);
        }
        let mut retained = Box::new(Document::decode(&serde_json::to_vec(&retiring.declaration)?).map_err(PreviewError::from)?);
        let target = scope(&mut retained, environment, &retiring.template, retiring.preview)?;
        let planned = run.bounded(async || retirement::plan(run, &retained, &target, host, Selection::Workloads).await).await?;
        let applied = Box::pin(planned.apply(run, &retained, host)).await?;
        if !applied.partial() {
            let address = Segment::Environment(target).into();
            let removed = claim.update(|draft| Ok::<_, StateFailure>(draft.records.remove(&address)));
            removed.await?;
        }
        Ok(Some(applied))
    }
    .await;
    released(claim, result).await
}

fn scope(document: &mut Document, production: &Name, template: &Name, preview: Preview) -> Result<Name, DeploymentError> {
    let original = crate::plan::environment(document, template)?;
    let placement = crate::plan::placement(document, original)?;
    let feasible = original.scheduling == Scheduling::Machine
        && original.machines.iter().all(|machine| machine.uses_ssh() && !machine.capacity.launches())
        && original.assets().next().is_none()
        && original.retire_machines.is_empty()
        && original.networks.is_empty()
        && original.backup.is_none()
        && (placement.routes.is_empty() || original.ingress.is_some() && original.routes.iter().all(|route| route.zone.as_ref().is_none_or(|zone| Some(zone) == original.zone.as_ref())))
        && placement.resources.daemons.is_empty()
        && placement.resources.instances.iter().all(|instance| matches!(instance.placed.hosting, Hosting::Machine { .. }));
    feasible.ok_or_else(|| PreviewError::Template(template.clone()))?;
    let secrets = original.secret_configuration().clone();
    let target = preview.environment(production)?;
    document.environment(target.name()).is_none().ok_or_else(|| PreviewError::Conflict(target.name().clone()))?;
    let name = target.name().clone();
    let declared = document.environments.iter_mut().find(|held| held.id.name() == template).ok_or_else(|| PreviewError::Template(template.clone()))?;
    declared.id = target;
    declared.label = Some(name.clone());
    declared.secret_config = Some(secrets);
    Ok(name)
}

fn index(document: &Document, environment: &Name, repository: NonZero<u64>) -> Result<Name, DeploymentError> {
    let name = Name::try_new(format!("previews-{}", preview_namespace(repository, environment)))?;
    document.environment(&name).is_none().ok_or_else(|| PreviewError::Conflict(name.clone()))?;
    Ok(name)
}
