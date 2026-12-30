use hickory_resolver::proto::rr::Name;
use uuid::Uuid;
use zirbana_accounts::{Observation, ProviderError, Refusal, Submission};

use super::{Zone, ZoneProvider, apex, public_zones, zone_candidates};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn create_once(provider: &dyn ZoneProvider, domain: &str, owner: Uuid, create: impl AsyncFnOnce(Name) -> Result<Submission, ProviderError>) -> Result<Submission, ProviderError> {
    let apex = apex(provider.provider(), domain)?;
    let zones = public_zones(provider, &apex).await?;
    match zones.iter().find(|zone| zone.is_owned_by(owner)) {
        Some(own) => Ok(Submission::new(&own.identity.id, None)),
        None if zones.is_empty() => create(apex).await,
        None => Err(provider.provider().refuse(zone_candidates(domain, &zones), Refusal::State("the account already has a zone for it"))),
    }
}

pub(super) async fn find_owned_zone(provider: &dyn ZoneProvider, domain: &str, owner: Uuid) -> Result<Option<Observation<Zone>>, ProviderError> {
    Ok(public_zones(provider, &apex(provider.provider(), domain)?).await?.into_iter().find(|zone| zone.is_owned_by(owner)))
}
