use core::ops::{Deref, RangeInclusive};
use core::time::Duration;
use std::collections::BTreeMap;

use async_trait::async_trait;
use jiff::Timestamp;
use secrecy::SecretString;
use uuid::Uuid;
use zirbana_accounts::{Observation, Operation, ProviderError, Refusal, Supplier};
use zirbana_reachability::paths::Trust;

use crate::offers::{Offer, Terms};
use crate::pools::Pool;
use crate::servers::{Backup, Copying, Endpoint, Login, Point, Server};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
#[expect(unnameable_types, reason = "only the contract of the suppliers names a native object")]
mod azure;
#[cfg(feature = "digitalocean")]
#[expect(unnameable_types, reason = "only the contract of the suppliers names a native object")]
mod digitalocean;
#[cfg(feature = "google")]
mod google;
#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
mod instances;
#[cfg(feature = "neon")]
#[expect(unnameable_types, reason = "only the contract of the suppliers names a native object")]
mod neon;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait DatabaseService: Supplier<Server> {
    async fn trust(&self, _: &Observation<Server>) -> Result<Trust, ProviderError> { Ok(Trust::Public) }
    async fn administrator_password(&self, _: &Observation<Server>, _: &str) -> Result<Option<SecretString>, ProviderError> { Ok(None) }

    async fn identity_login(&self, server: &Observation<Server>, _: &Endpoint, _: &str) -> Result<Login, ProviderError> {
        Err(self.provider().refuse(&server.identity.id, Refusal::Unsupported("its roles sign in with passwords alone")))
    }

    async fn reset_administrator(&self, server: &Observation<Server>, user: &str, password: Option<&SecretString>, request: Uuid) -> Result<Operation, ProviderError>;

    // --- [POOLS]

    fn pools<'server>(&'server self, _: &'server Observation<Server>) -> Option<Box<dyn Supplier<Pool> + 'server>> { None }

    // --- [COPIES]

    fn copying(&self, server: &Observation<Server>, point: &Point) -> Result<Copying, ProviderError>;

    async fn backups(&self, _: &str) -> Result<Vec<Backup>, ProviderError> { Ok(Vec::new()) }
    async fn latest(&self, _: &Observation<Server>) -> Result<(Point, Timestamp), ProviderError> { Ok((Point::Latest, Timestamp::now())) }

    async fn window(&self, server: &Observation<Server>) -> Result<RangeInclusive<Timestamp>, ProviderError> {
        let (now, retention) = (Timestamp::now(), server.observed.retention.ok_or_else(|| ProviderError::incomplete(self.provider(), &server.identity.id))?);
        Ok(server.observed.created_at.map_or(now - retention, |created| created.max(now - retention))..=now)
    }

    async fn parameters(&self, _: &Observation<Server>) -> Result<BTreeMap<String, String>, ProviderError> { Ok(BTreeMap::new()) }

    async fn configure(&self, server: &Observation<Server>, parameters: &BTreeMap<String, String>, _: Uuid, _: Duration) -> Result<(), ProviderError> {
        parameters.is_empty().ok_or_else(|| self.provider().refuse(&server.identity.id, Refusal::Unsupported("server parameters are set nowhere but at the supplier")))
    }

    // --- [OFFERS]

    async fn find_offer(&self, terms: &Terms<'_>) -> Result<Option<Offer>, ProviderError>;
}

#[expect(deref_into_dyn_supertrait, reason = "the operations of a supplier are inherent to its trait object, and no method call coerces to it")]
impl<'account> Deref for dyn DatabaseService + 'account {
    type Target = dyn Supplier<Server> + 'account;

    fn deref(&self) -> &Self::Target { self }
}

impl dyn DatabaseService + '_ {
    pub async fn offer(&self, terms: &Terms<'_>) -> Result<Offer, ProviderError> {
        let unavailable = || {
            let region = self.location().region.as_deref().unwrap_or("the account");
            self.provider().refuse(format_args!("{} {} in {region}", terms.engine, terms.size), Refusal::Unsupported("the provider lists no offer of this size there"))
        };
        self.capabilities().engines.contains(&terms.engine).ok_or_else(unavailable)?;
        Ok(self.find_offer(terms).await?.ok_or_else(unavailable)?.reviewed(terms))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "azure", feature = "digitalocean"))]
fn nonempty<'wire, D: serde::Deserializer<'wire>>(field: D) -> Result<Option<String>, D::Error> {
    serde::Deserialize::deserialize(field).map(|text: Option<String>| text.filter(|text| !text.is_empty()))
}
