use core::num::NonZero;
use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana_document::definition::Document;
use zirbana_document::environment::{Scheduling, Visibility};
use zirbana_document::error::Refusal;
use zirbana_document::names::Name;
use zirbana_document::process::Ready;
use zirbana_plan::instances::Hosting;
use zirbana_state::bucket::Revision;
use zirbana_state::environment::{EnvironmentState, StateBasis};
use zirbana_state::error::StateError;
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationId, OperationOutcome, OperationTarget, ReleaseSource};
use zirbana_vendors::account::Accounts;

use super::{Preview, preview_namespace};
use crate::error::DeploymentError;
use crate::rollout::Promotion;
use crate::host::{Host, Run, processors};
use crate::inventory::access_inputs;
use crate::remote::Storage;
use crate::retirement::{self, Applied, Selection};

// --- [RECORDS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivePreview {
    pub template: Name,
    pub preview: Preview,
    pub revision: Revision,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DeliveryState {
    pub backend: Name,
    pub basis: StateBasis,
    pub applied: Option<ReleaseSource>,
    pub previews: BTreeMap<NonZero<u64>, ActivePreview>,
    pub generations: BTreeMap<NonZero<u64>, Revision>,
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
    Declaration(#[from] serde_json::Error),
    #[error(transparent)]
    Name(#[from] Refusal),
    #[error(transparent)]
    Store(#[from] StateError),
    #[error(transparent)]
    Deployment(#[from] DeploymentError),
}

// --- [OBSERVATION] ----------------------------------------------------------------------

pub async fn delivery_state(document: &Document, environment: &Name, host: &Host, repository: NonZero<u64>) -> Result<DeliveryState, PreviewError> {
    let storage = storage(document, environment, host).await?;
    let index = index(document, environment, repository)?;
    let store = storage.at(&document.backend);
    let (release, previews) = tokio::join!(store.read(environment), store.read(&index));
    let release = release?;
    let applied = release.applied.as_ref().and_then(|applied| {
        let operation = release.journal().get(&OperationId { revision: applied.revision, target: OperationTarget::Release, action: OperationAction::Apply })?;
        operation.receipts().iter().find_map(|receipt| match receipt {
            NativeReceipt::ReleaseSource(source) => Some(*source),
            _ => None,
        })
    });
    let previews = previews?;
    let entries = preview_index(&previews, repository);
    let generations = entries.iter().map(|(&pull, entry)| (pull, entry.revision)).collect();
    let previews = entries.into_iter().filter_map(|(pull, entry)| entry.active.map(|(active, _)| (pull, active))).collect();
    Ok(DeliveryState { backend: document.backend.clone(), basis: release.basis()?, applied, previews, generations })
}

struct Entry<'state> {
    revision: Revision,
    at: Timestamp,
    active: Option<(ActivePreview, Option<&'state Value>)>,
}

fn preview_index(state: &EnvironmentState, repository: NonZero<u64>) -> BTreeMap<NonZero<u64>, Entry<'_>> {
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

pub async fn apply_preview(
    run: &mut Run,
    mut document: Document,
    declaration: Value,
    environment: &Name,
    host: &Host,
    template: &Name,
    preview: Preview,
    basis: Option<Revision>,
) -> Result<crate::rollout::Applied, PreviewError> {
    let expires = preview.expires;
    (Timestamp::now() < expires).ok_or(PreviewError::Expired(expires))?;
    let storage = storage(&document, environment, host).await?;
    let index = index(&document, environment, preview.source.repository)?;
    let holder = host.claimant(format_args!("preview {environment}")).map_err(StateError::from)?;
    let backend = document.backend.clone();
    let (mut state, mut lock) = storage.at(&backend).open(&index, &holder).await?;
    let result = async {
        let now = Timestamp::now();
        (now < expires).then_some(()).ok_or(PreviewError::Expired(expires))?;
        let entries = preview_index(&state, preview.source.repository);
        let current = entries.get(&preview.pull);
        (current.map(|entry| entry.revision) == basis).then_some(()).ok_or(PreviewError::Changed(preview.pull))?;
        let public = crate::plan::environment(&document, template)?.routes.iter().any(|route| route.visibility == Visibility::Public);
        match entries.values().filter_map(|entry| entry.active.as_ref()).find(|(active, _)| public && active.template == *template && active.preview.pull != preview.pull) {
            Some((active, _)) => return Err(PreviewError::Gateway { template: template.clone(), pull: active.preview.pull }),
            None => (),
        }
        let receipt = NativeReceipt::Preview { commit: preview.source.commit, expires, declaration: Some(declaration) };
        let (target, operation) = scope(&mut document, environment, template, preview, OperationAction::Apply, now)?;
        let id = current
            .and_then(|entry| {
                let id = OperationId { revision: entry.revision, ..operation.clone() };
                state.journal().get(&id).filter(|prior| prior.receipts().contains(&receipt)).map(|_| id)
            })
            .unwrap_or(operation);
        let _request = lock.intend(&mut state, &id, now, None).await?;
        lock.receive(&mut state, &id, receipt).await?;
        let applied = crate::plan::Proposal::prepare(run, &document, &target, host, None).await?.apply(run, Some(Promotion { source: preview.source, expected: None })).await?;
        match applied.failures.is_empty() {
            true => lock.finish(&mut state, &id, OperationOutcome::Applied, Timestamp::now()).await?,
            false => (),
        }
        Ok(applied)
    }
    .await;
    release(result, lock.release().await)
}

pub async fn retire_preview(run: &mut Run, document: &Document, declaration: &Value, environment: &Name, host: &Host, active: &ActivePreview) -> Result<Option<Applied>, PreviewError> {
    let storage = storage(document, environment, host).await?;
    let index = index(document, environment, active.preview.source.repository)?;
    let holder = host.claimant(format_args!("retire preview {environment}")).map_err(StateError::from)?;
    let (mut state, mut lock) = storage.at(&document.backend).open(&index, &holder).await?;
    let current = preview_index(&state, active.preview.source.repository).remove(&active.preview.pull).and_then(|entry| entry.active).map(|(active, original)| (active, original.unwrap_or(declaration).clone()));
    let result = match current {
        Some((current, original)) if current == *active =>
            async {
                let mut document = serde_json::from_value(original)?;
                let now = Timestamp::now();
                let (target, operation) = scope(&mut document, environment, &active.template, active.preview, OperationAction::Retire, now)?;
                let operation = state
                    .journal()
                    .iter()
                    .filter(|(id, prior)| id.target == operation.target && id.action == operation.action && prior.outcome().is_none() && prior.at() >= active.revision.at)
                    .max_by_key(|(id, prior)| (prior.at(), id.revision.id))
                    .map_or(operation, |(id, _)| id.clone());
                let _request = lock.intend(&mut state, &operation, now, None).await?;
                detach(run, &document, &target, host, operation.revision).await?;
                document.environments.iter_mut().filter(|candidate| candidate.id.name() == &target).for_each(|preview| preview.routes.clear());
                let planned = run.bounded(async || retirement::plan(&document, &target, host, Selection::Workloads).await).await?;
                let applied = planned.apply(run, &document, host).await?;
                match applied.partial() {
                    true => (),
                    false => {
                        lock.complete(&mut state, &operation, NativeReceipt::Removed, Timestamp::now()).await?;
                    }
                }
                Ok(Some(applied))
            }
            .await,
        Some(_) | None => Ok(None),
    };
    release(result, lock.release().await)
}

fn scope(document: &mut Document, production: &Name, template: &Name, preview: Preview, action: OperationAction, at: Timestamp) -> Result<(Name, OperationId), PreviewError> {
    let (repository, pull) = (preview.source.repository, preview.pull);
    let index = document.environments.iter().position(|environment| environment.id.name() == template).ok_or_else(|| DeploymentError::absent(document, template))?;
    let original = &document.environments[index];
    let placement = zirbana_plan::placement::placed(document, original).map_err(|refusals| DeploymentError::Refused { environment: Some(template.clone()), refusals })?;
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
    let declared = &mut document.environments[index];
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

async fn storage(document: &Document, environment: &Name, host: &Host) -> Result<Storage, DeploymentError> {
    let (held, _) = access_inputs(document, crate::plan::environment(document, environment)?, host).await;
    Storage::load(document, host, &held).await
}

async fn detach(run: &mut Run, document: &Document, environment: &Name, host: &Host, revision: Revision) -> Result<(), PreviewError> {
    let preview = crate::plan::environment(document, environment)?;
    let Some(ingress) = preview.ingress.as_ref().filter(|_| !preview.routes.is_empty()) else { return Ok(()) };
    let machine = preview.machines.iter().find(|machine| machine.id == ingress.machine).ok_or_else(|| PreviewError::Template(environment.clone()))?;
    let (held, native) = access_inputs(document, preview, host).await;
    let accounts = Accounts::new(&held.names, native);
    let (mut machines, _) = crate::remote::access(document, preview, host, &held, &accounts, [machine], processors()?).await?;
    let connection = machines.remove(machine.id.name()).ok_or_else(|| PreviewError::Template(environment.clone()))??.connected(machine.id.name())?;
    let docker = zirbana_docker::endpoint::dialed(&connection).map_err(DeploymentError::from)?;
    let store = Storage::load(document, host, &held).await?;
    let holder = host.claimant(format_args!("drain preview {environment}")).map_err(StateError::from)?;
    let (mut state, mut lock) = store.at(&document.backend).open(environment, &holder).await?;
    let project = zirbana_docker::project::project(&document.backend, environment);
    let within = document.timeout.unwrap_or_else(Ready::within).into();
    let result = run.bounded(async || crate::ingress::detach(&project, &docker, &machine.id, &mut state, &mut lock, revision, within).await).await;
    release(result.map_err(PreviewError::from), lock.release().await)
}

fn release<T>(result: Result<T, PreviewError>, released: Result<(), StateError>) -> Result<T, PreviewError> {
    match (result, released) {
        (Err(error), Err(released)) => {
            tracing::error!(error = %released, "could not release the preview index claim");
            Err(error)
        }
        (result, released) => result.and_then(|output| released.map(|()| output).map_err(PreviewError::from)),
    }
}
