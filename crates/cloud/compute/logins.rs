use async_trait::async_trait;
use zirbana_accounts::{Observation, ProviderError, Refusal, Resource, Scope};

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Logins<T: Resource>: Scope {
    async fn user(&self, _: &Observation<T>, _: &str) -> Result<Option<String>, ProviderError> { Ok(None) }

    async fn key_authority(&self, _: &Observation<T>, _: LoginKey<'_>) -> Result<KeyAuthority, ProviderError> { Ok(KeyAuthority::Guest) }

    async fn change_key(&self, found: &Observation<T>, _: KeyChange<'_>) -> Result<(), ProviderError> {
        Err(self.provider().refuse(&found.identity.id, Refusal::Unsupported("the provider keeps no login keys for it")))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAuthority {
    Guest,
    Machine,
    Shared,
}

#[derive(Debug, Clone, Copy)]
pub struct LoginKey<'key> {
    pub user: &'key str,
    pub public: &'key str,
}

#[derive(Debug, Clone, Copy)]
pub enum KeyChange<'key> {
    Authorize(LoginKey<'key>),
    Revoke(LoginKey<'key>),
}
