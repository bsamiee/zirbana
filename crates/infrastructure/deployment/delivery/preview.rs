use core::num::NonZero;
use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana::environment::Scheduling;
use zirbana::errors::InvalidValue;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::route::Visibility;
use zirbana_placement::services::Hosting;
use zirbana_state::environment::{ClaimStore, Snapshot, StateBasis};
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget, ReleaseSource, Revision};

use super::github::{Preview, preview_namespace};
use crate::DeploymentError;
use crate::host::{Host, Run, released};
use crate::inventory::access_inputs;
use crate::plan::Proposal;
use crate::record::Deployed;
use crate::remote::environment_store;
use crate::retirement::{self, Selection};
use crate::rollout::{Applied, Promotion};

// --- [RECORDS] -------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ActivePreview {
    pub(crate) template: Name,
    pub(crate) preview: Preview,
    pub(crate) revision: Revision,
}

#[derive(Debug)]
pub(crate) struct State {
    pub(crate) backend: Name,
    pub(crate) basis: StateBasis,
    pub(crate) applied: Option<ReleaseSource>,
    pub(crate) previews: BTreeMap<NonZero<u64>, ActivePreview>,
    pub(crate) generations: BTreeMap<NonZero<u64>, Revision>,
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
    #[error(transparent)]
    Name(#[from] InvalidValue),
}

// --- [OBSERVATION] ---------------------------------------------------------------------

pub(crate) async fn state(document: &Document, environment: &Name, host: &Host, repository: NonZero<u64>) -> Result<State, DeploymentError> {
    let index = index(document, environment, repository)?;
    let (held, _) = access_inputs(document, crate::plan::environment(document, environment)?, host).await;
    let storage = environment_store(document, host, &held).await?;
    let (release, recorded) = tokio::join!(storage.read(environment), storage.read(&index));
    let (release, recorded) = (release?, recorded?);
    let entries = preview_index(&recorded, repository);
    let generations = entries.iter().map(|(&pull, entry)| (pull, entry.revision)).collect();
    let previews = entries.into_iter().filter_map(|(pull, entry)| entry.active.map(|(active, _)| (pull, active))).collect();
    Ok(State { backend: document.backend.clone(), basis: release.basis()?, applied: applied_source(&release), previews, generations, storage })
}

fn applied_source(release: &Snapshot<Deployed>) -> Option<ReleaseSource> {
    crate::release::lineage(release, release.applied()?.revision).find_map(|revision| {
        release.journal().for_revision(revision).filter(|(id, _)| id.target == OperationTarget::Release).flat_map(|(_, operation)| operation.receipts()).find_map(|receipt| match receipt {
            NativeReceipt::ReleaseSource(source) => Some(*source),
            _ => None,
        })
    })
}

struct Entry<'state> {
    revision: Revision,
    at: Timestamp,
    active: Option<(ActivePreview, Option<&'state Value>)>,
}

fn preview_index(state: &Snapshot<Deployed>, repository: NonZero<u64>) -> BTreeMap<NonZero<u64>, Entry<'_>> {
    let entries = state.journal().iter().filter_map(|(id, operation)| {
        let OperationTarget::Preview { repository: origin, pull, environment } = &id.target else { return None };
        let active = match (*origin == repository, id.action, operation.outcome(), operation.receipts().first()) {
            (true, OperationAction::Retire, Some(OperationOutcome::Applied), _) => None,
            (true, OperationAction::Apply, _, Some(NativeReceipt::Preview { commit, expires, declaration })) => {
                let preview = Preview { source: ReleaseSource { repository, commit: *commit }, pull: *pull, expires: *expires };
                Some((ActivePreview { template: environment.name().clone(), preview, revision: id.revision }, declaration.as_ref()))
            }
            _ => return None,
        };
        Some((*pull, Entry { revision: id.revision, at: operation.at(), active }))
    });
    entries.into_grouping_map().max_by_key(|_, entry| (entry.at, entry.revision.id)).into_iter().collect()
}

// --- [DEPLOYMENT] ----------------------------------------------------------------------

pub(crate) async fn apply_preview(
    run: &mut Run,
    (mut document, declaration): (Document, Value),
    (environment, storage): (&Name, &ClaimStore),
    host: &Host,
    template: &Name,
    preview: Preview,
    basis: Option<Revision>,
) -> Result<Applied, DeploymentError> {
    let expires = preview.expires;
    let index = index(&document, environment, preview.source.repository)?;
    let mut claim = storage.open(&index, &host.claimant(format_args!("preview {environment}"))?).await?;
    let result = Box::pin(async {
        let now = Timestamp::now();
        (now < expires).ok_or(PreviewError::Expired(expires))?;
        let entries = preview_index(claim.state(), preview.source.repository);
        let current = entries.get(&preview.pull);
        (current.map(|entry| entry.revision) == basis).ok_or(PreviewError::Changed(preview.pull))?;
        if let Some((active, _)) = current.and_then(|entry| entry.active.as_ref()).filter(|(active, _)| active.template != *template) {
            let reason = format!("pull request {} has an active preview from template {}; retire it before switching templates", preview.pull, active.template);
            return Err(DeploymentError::Unsupported { target: template.clone(), reason });
        }
        if crate::plan::environment(&document, template)?.routes.iter().any(|route| route.visibility == Visibility::Public)
            && let Some((active, _)) = entries.values().filter_map(|entry| entry.active.as_ref()).find(|(active, _)| active.template == *template && active.preview.pull != preview.pull)
        {
            return Err(PreviewError::Gateway { template: template.clone(), pull: active.preview.pull }.into());
        }
        let receipt = NativeReceipt::Preview { commit: preview.source.commit, expires, declaration: Some(declaration) };
        let (target, operation) = scope(&mut document, environment, template, preview, OperationAction::Apply, now)?;
        let resumed = current.map(|entry| OperationId { revision: entry.revision, ..operation.clone() });
        let id = resumed.filter(|id| claim.state().journal().get(id).is_some_and(|prior| prior.receipts().contains(&receipt))).unwrap_or(operation);
        claim.dispatch(&id, now, None, receipt).await?;
        let applied = Box::pin(Proposal::prepare(run, &document, &target, host, None).await?.apply(run, Some(Promotion { source: preview.source, expected: None }))).await?;
        if applied.failures.is_empty() {
            claim.finish(&id, OperationOutcome::Applied, Timestamp::now()).await?;
        }
        Ok(applied)
    })
    .await;
    released(claim, result).await
}

pub(crate) async fn retire_preview(
    run: &mut Run,
    (document, declaration): (&Document, &Value),
    (environment, storage): (&Name, &ClaimStore),
    host: &Host,
    active: &ActivePreview,
) -> Result<Option<retirement::Applied>, DeploymentError> {
    let index = index(document, environment, active.preview.source.repository)?;
    let mut claim = storage.open(&index, &host.claimant(format_args!("retire preview {environment}"))?).await?;
    let result = async {
        let recorded = preview_index(claim.state(), active.preview.source.repository).remove(&active.preview.pull).and_then(|entry| entry.active);
        let Some((_, original)) = recorded.filter(|(current, _)| current == active) else { return Ok(None) };
        let mut retained = serde_path_to_error::deserialize::<_, Box<Document>>(original.unwrap_or(declaration)).map_err(PreviewError::from)?;
        let now = Timestamp::now();
        let (target, operation) = scope(&mut retained, environment, &active.template, active.preview, OperationAction::Retire, now)?;
        let prior = claim.state().journal().unsettled_for(&operation.target, operation.action).filter(|(_, prior)| prior.at() >= active.revision.at);
        let operation = prior.map_or(operation, |(id, _)| id.clone());
        claim.intend(&operation, now, None).await?;
        let planned = run.bounded(async || retirement::plan(&retained, &target, host, Selection::Workloads).await).await?;
        let applied = Box::pin(planned.apply(run, &retained, host)).await?;
        if !applied.partial() {
            claim.complete(&operation, NativeReceipt::Removed, Timestamp::now()).await?;
        }
        Ok(Some(applied))
    }
    .await;
    released(claim, result).await
}

fn scope(document: &mut Document, production: &Name, template: &Name, preview: Preview, action: OperationAction, at: Timestamp) -> Result<(Name, OperationId), DeploymentError> {
    let (repository, pull) = (preview.source.repository, preview.pull);
    let original = document.environment(template).ok_or_else(|| DeploymentError::absent(document, template))?;
    let placement = zirbana_placement::placement::placed(document, original).map_err(|refusals| DeploymentError::Refused { environment: Some(template.clone()), refusals })?;
    let feasible = original.scheduling == Scheduling::Machine
        && original.machines.iter().all(|machine| machine.uses_ssh() && machine.provisioning().is_none())
        && original.machine_assets.0.is_empty()
        && original.retire_machines.is_empty()
        && original.networks.is_empty()
        && original.backup.is_none()
        && (placement.routes.is_empty() || original.ingress.is_some() && original.routes.iter().all(|route| route.zone.as_ref().is_none_or(|zone| Some(zone) == original.zone.as_ref())))
        && placement.resources.daemons.is_empty()
        && placement.resources.instances.iter().all(|instance| matches!(instance.placed.hosting, Hosting::Machine { .. }));
    feasible.ok_or_else(|| PreviewError::Template(template.clone()))?;
    let environment = original.id.clone();
    let secrets = original.secret_configuration().clone();
    let target = preview.environment(production).map_err(PreviewError::from)?;
    document.environment(target.name()).is_none().ok_or_else(|| PreviewError::Conflict(target.name().clone()))?;
    let name = target.name().clone();
    let declared = document.environments.iter_mut().find(|held| held.id.name() == template).ok_or_else(|| PreviewError::Template(template.clone()))?;
    declared.id = target;
    declared.label = Some(name.clone());
    declared.secret_config = Some(secrets);
    Ok((name, OperationId { revision: Revision::new(at), target: OperationTarget::Preview { repository, pull, environment }, action }))
}

fn index(document: &Document, environment: &Name, repository: NonZero<u64>) -> Result<Name, PreviewError> {
    let name = Name::try_new(format!("previews-{}", preview_namespace(repository, environment)))?;
    document.environment(&name).is_none().ok_or_else(|| PreviewError::Conflict(name.clone()))?;
    Ok(name)
}
