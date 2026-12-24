use core::fmt::Debug;

use async_trait::async_trait;
use uuid::Uuid;
use zirbana_accounts::{Identity, Lookup, Observation, Operation, Progress, Provider, ProviderError, Submission};

use crate::disks::Disk;
use crate::machines::{Instance, MachineIdentity};

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Scope: Debug + Send + Sync {
    fn provider(&self) -> Provider;

    async fn instance(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Instance>>, ProviderError>;

    async fn disk(&self, _: Lookup<'_>) -> Result<Option<Observation<Disk>>, ProviderError> { Ok(None) }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError>;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn recorded<T>(provider: Provider, found: Option<Observation<T>>, (id, immutable): (&str, &str), owner: Option<Uuid>) -> Result<Observation<T>, ProviderError> {
    let refused = |reason| ProviderError::configuration(provider, id, reason);
    let found = found.ok_or_else(|| refused("it does not exist"))?;
    found.is(provider, id, immutable).ok_or_else(|| refused("it no longer has its recorded identity"))?;
    (found.owner == owner).then_some(found).ok_or_else(|| refused("it has another owner"))
}

pub(crate) fn claimable<T>(provider: Provider, found: Option<Observation<T>>, (id, immutable): (&str, &str), owner: Uuid) -> Result<Option<Observation<T>>, ProviderError> {
    match found {
        Some(found) if found.owner == Some(owner) && found.is(provider, id, immutable) => Ok(None),
        found => recorded(provider, found, (id, immutable), None).map(Some),
    }
}

pub(crate) async fn holder(scope: &dyn Scope, machine: MachineIdentity<'_>) -> Result<Observation<Instance>, ProviderError> {
    recorded(scope.provider(), scope.instance(Lookup::Id(machine.id)).await?, (machine.id, machine.immutable), machine.owner)
}

pub(crate) async fn remove<T>(
    held: &Observation<T>,
    provider: Provider,
    found: Option<Observation<T>>,
    delete: impl AsyncFnOnce(Observation<T>) -> Result<Option<Operation>, ProviderError>,
) -> Result<Submission, ProviderError> {
    let Identity { id, immutable } = &held.identity;
    let owner = held.owner.ok_or_else(|| ProviderError::configuration(provider, id, "deleting it requires its recorded owner"))?;
    let operation = match found {
        Some(found) => delete(recorded(provider, Some(found), (id, immutable), Some(owner))?).await?,
        None => None,
    };
    Ok(Submission::new(id, operation))
}
