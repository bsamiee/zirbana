use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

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
use zirbana_state::errors::StateFailure;
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget, ReleaseSource, Revision};

use super::github::{Preview, preview_namespace};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::host::{Host, Run, processors};
use crate::inventory::access_inputs;
use crate::record::Deployed;
use crate::remote::environment_store;
use crate::retirement::{self, Applied, Selection};
use crate::rollout::Promotion;

// --- [RECORDS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ActivePreview {
    pub(crate) template: Name,
    pub(crate) preview: Preview,
    pub(crate) revision: Revision,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct State {
    pub(crate) backend: Name,
    pub(crate) basis: StateBasis,
    pub(crate) applied: Option<ReleaseSource>,
    pub(crate) previews: BTreeMap<NonZero<u64>, ActivePreview>,
    pub(crate) generations: BTreeMap<NonZero<u64>, Revision>,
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
    #[error(transparent)]
    Store(#[from] StateFailure),
    #[error(transparent)]
    Deployment(#[from] DeploymentError),
    #[error("{source}. Releasing the preview claim also failed: {release}")]
    Claim { source: Box<Self>, release: Box<StateFailure> },
}

// --- [OBSERVATION] ----------------------------------------------------------------------

pub(crate) async fn state(document: &Document, environment: &Name, host: &Host, repository: NonZero<u64>) -> Result<State, PreviewError> {
    let index = index(document, environment, repository)?;
    let storage = storage(document, environment, host).await?;
    let store = &storage;
    let (release, previews) = tokio::join!(store.read(environment), store.read(&index));
    let release = release?;
    let applied = applied_source(&release);
    let recorded = previews?;
    let entries = preview_index(&recorded, repository);
    let generations = entries.iter().map(|(&pull, entry)| (pull, entry.revision)).collect();
    let active = entries.into_iter().filter_map(|(pull, entry)| entry.active.map(|(active, _)| (pull, active))).collect();
    Ok(State { backend: document.backend.clone(), basis: release.basis()?, applied, previews: active, generations })
}

fn applied_source(release: &Snapshot<Deployed>) -> Option<ReleaseSource> {
    let mut seen = BTreeSet::new();
    let mut current = release.applied()?.revision;
    while seen.insert(current) {
        let (_, operation) =
            release.journal().for_revision(current).find(|(id, _)| id.target == OperationTarget::Release && matches!(id.action, OperationAction::Apply | OperationAction::Rollback))?;
        match operation.receipts().iter().find_map(|receipt| match receipt {
            NativeReceipt::ReleaseSource(source) => Some(Ok(*source)),
            NativeReceipt::Rollback { to, .. } => Some(Err(*to)),
            _ => None,
        })? {
            Ok(source) => return Some(source),
            Err(target) => current = target,
        }
    }
    None
}

struct Entry<'state> {
    revision: Revision,
    at: Timestamp,
    active: Option<(ActivePreview, Option<&'state Value>)>,
}

fn preview_index(state: &Snapshot<Deployed>, repository: NonZero<u64>) -> BTreeMap<NonZero<u64>, Entry<'_>> {
    let mut latest = BTreeMap::new();
    for (id, operation) in state.journal().iter() {
        let OperationTarget::Preview { repository: origin, pull, environment } = &id.target else { continue };
        let value = match (*origin == repository, id.action, operation.outcome(), operation.receipts().first()) {
            (true, OperationAction::Retire, Some(OperationOutcome::Applied), _) => None,
            (true, OperationAction::Apply, _, Some(NativeReceipt::Preview { commit, expires, declaration })) => Some((
                ActivePreview {
                    template: environment.name().clone(),
                    preview: Preview { source: ReleaseSource { repository, commit: *commit }, pull: *pull, expires: *expires },
                    revision: id.revision,
                },
                declaration.as_ref(),
            )),
            _ => continue,
        };
        let observed = Entry { revision: id.revision, at: operation.at(), active: value };
        match latest.entry(*pull) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(observed);
            }
            std::collections::btree_map::Entry::Occupied(mut entry) if (observed.at, observed.revision.id) > (entry.get().at, entry.get().revision.id) => {
                entry.insert(observed);
            }
            std::collections::btree_map::Entry::Occupied(_) => (),
        }
    }
    latest
}

// --- [DEPLOYMENT] -----------------------------------------------------------------------

pub(crate) async fn apply_preview(
    run: &mut Run,
    (mut document, declaration): (Document, Value),
    environment: &Name,
    host: &Host,
    template: &Name,
    preview: Preview,
    basis: Option<Revision>,
) -> Result<crate::rollout::Applied, PreviewError> {
    let expires = preview.expires;
    (Timestamp::now() < expires).ok_or(PreviewError::Expired(expires))?;
    let index = index(&document, environment, preview.source.repository)?;
    let storage = run.bounded(async || storage(&document, environment, host).await).await?;
    let holder = host.claimant(format_args!("preview {environment}")).map_err(StateFailure::from)?;
    let mut claim = storage.open(&index, &holder).await?;
    let result = Box::pin(async {
        let now = Timestamp::now();
        (now < expires).then_some(()).ok_or(PreviewError::Expired(expires))?;
        let entries = preview_index(claim.state(), preview.source.repository);
        let current = entries.get(&preview.pull);
        (current.map(|entry| entry.revision) == basis).then_some(()).ok_or(PreviewError::Changed(preview.pull))?;
        if let Some((active, _)) = current.and_then(|entry| entry.active.as_ref()).filter(|(active, _)| active.template != *template) {
            return Err(DeploymentError::Unsupported {
                target: template.clone(),
                reason: format!("pull request {} has an active preview from template {}; retire it before switching templates", preview.pull, active.template),
            }
            .into());
        }
        if crate::plan::environment(&document, template)?.routes.iter().any(|route| route.visibility == Visibility::Public)
            && let Some((active, _)) = entries.values().filter_map(|entry| entry.active.as_ref()).find(|(active, _)| active.template == *template && active.preview.pull != preview.pull)
        {
            return Err(PreviewError::Gateway { template: template.clone(), pull: active.preview.pull });
        }
        let receipt = NativeReceipt::Preview { commit: preview.source.commit, expires, declaration: Some(declaration) };
        let (target, operation) = scope(&mut document, environment, template, preview, OperationAction::Apply, now)?;
        let id = current
            .and_then(|entry| {
                let id = OperationId { revision: entry.revision, ..operation.clone() };
                claim.state().journal().get(&id).filter(|prior| prior.receipts().contains(&receipt)).map(|_| id)
            })
            .unwrap_or(operation);
        claim.dispatch(&id, now, None, receipt).await?;
        let applied = Box::pin(crate::plan::Proposal::prepare(run, &document, &target, host, None).await?.apply(run, Some(Promotion { source: preview.source, expected: None }))).await?;
        if applied.failures.is_empty() {
            claim.finish(&id, OperationOutcome::Applied, Timestamp::now()).await?
        }
        Ok(applied)
    })
    .await;
    claim.release_after(result, preview_release).await
}

pub(crate) async fn retire_preview(run: &mut Run, document: &Document, declaration: &Value, environment: &Name, host: &Host, active: &ActivePreview) -> Result<Option<Applied>, PreviewError> {
    let index = index(document, environment, active.preview.source.repository)?;
    let storage = run.bounded(async || storage(document, environment, host).await).await?;
    let holder = host.claimant(format_args!("retire preview {environment}")).map_err(StateFailure::from)?;
    let mut claim = storage.open(&index, &holder).await?;
    let current = preview_index(claim.state(), active.preview.source.repository)
        .remove(&active.preview.pull)
        .and_then(|entry| entry.active)
        .filter(|(current, _)| current == active)
        .map(|(_, original)| serde_path_to_error::deserialize::<_, Box<Document>>(original.unwrap_or(declaration)));
    let result = match current {
        Some(original) =>
            async {
                let mut preview_document = original?;
                let now = Timestamp::now();
                let (target, operation) = scope(&mut preview_document, environment, &active.template, active.preview, OperationAction::Retire, now)?;
                let operation = claim
                    .state()
                    .journal()
                    .iter()
                    .filter(|(id, prior)| id.target == operation.target && id.action == operation.action && prior.outcome().is_none() && prior.at() >= active.revision.at)
                    .max_by_key(|(id, prior)| (prior.at(), id.revision.id))
                    .map_or(operation, |(id, _)| id.clone());
                let _request = claim.intend(&operation, now, None).await?;
                detach(run, &preview_document, &target, host, operation.revision).await?;
                preview_document.environments.iter_mut().filter(|candidate| candidate.id.name() == &target).for_each(|preview| preview.routes.clear());
                let planned = run.bounded(async || retirement::plan(&preview_document, &target, host, Selection::Workloads).await).await?;
                let applied = Box::pin(planned.apply(run, &preview_document, host)).await?;
                if !applied.partial() {
                    claim.complete(&operation, NativeReceipt::Removed, Timestamp::now()).await?;
                }
                Ok(Some(applied))
            }
            .await,
        None => Ok(None),
    };
    claim.release_after(result, preview_release).await
}

fn scope(document: &mut Document, production: &Name, template: &Name, preview: Preview, action: OperationAction, at: Timestamp) -> Result<(Name, OperationId), PreviewError> {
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
        && placement.resources.instances.iter().all(|instance| matches!(instance.placed.form, Hosting::Machine { .. }));
    feasible.ok_or_else(|| PreviewError::Template(template.clone()))?;
    let environment = original.id.clone();
    let secrets = original.secret_configuration().clone();
    let target = preview.environment(production)?;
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

async fn storage(document: &Document, environment: &Name, host: &Host) -> Result<ClaimStore, DeploymentError> {
    let (held, _) = access_inputs(document, crate::plan::environment(document, environment)?, host).await;
    environment_store(document, host, &held).await
}

async fn detach(run: &mut Run, document: &Document, environment: &Name, host: &Host, revision: Revision) -> Result<(), PreviewError> {
    let preview = crate::plan::environment(document, environment)?;
    let Some(ingress) = preview.ingress.as_ref().filter(|_| !preview.routes.is_empty()) else { return Ok(()) };
    let machine = preview.machines.iter().find(|machine| machine.id == ingress.machine).ok_or_else(|| PreviewError::Template(environment.clone()))?;
    let (docker, store, holder) = run
        .bounded(async || {
            let (held, native) = access_inputs(document, preview, host).await;
            let accounts = Accounts::new(&held.names, native);
            let (mut machines, _) = crate::remote::access(document, preview, host, &held, &accounts, [machine], processors()?).await?;
            let connection = machines.remove(machine.id.name()).ok_or_else(|| PreviewError::Template(environment.clone()))??.connected(machine.id.name())?;
            let docker = zirbana_docker::Docker::connect(zirbana_docker::Host::from(&connection)).map_err(DeploymentError::from)?;
            let store = environment_store(document, host, &held).await?;
            let holder = host.claimant(format_args!("drain preview {environment}")).map_err(StateFailure::from)?;
            Ok::<_, PreviewError>((docker, store, holder))
        })
        .await?;
    let mut claim = store.open(environment, &holder).await?;
    let project = crate::ownership::project(&document.backend, environment);
    let within = run.readiness_deadline(document.timeout).saturating_duration_since(tokio::time::Instant::now());
    let result = run.bounded(async || crate::ingress::detach(&project, &docker, &machine.id, &mut claim, revision, within).await).await;
    claim.release_after(result.map_err(PreviewError::from), preview_release).await
}

fn preview_release(source: PreviewError, release: StateFailure) -> PreviewError { PreviewError::Claim { source: Box::new(source), release: Box::new(release) } }
