use core::num::NonZero;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Observation, Provider, ProviderError, Resource, Standing, Supplier};

use crate::servers::{Endpoint, Server};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "digitalocean")]
mod digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pool {
    pub server: String,
    pub database: String,
    pub user: Option<String>,
    pub mode: Mode,
    pub size: NonZero<u32>,
    pub endpoints: Vec<Endpoint>,
    pub connection_name: String,
}

impl Pool {
    #[must_use]
    pub fn settings(&self) -> Settings<'_> { Settings { database: &self.database, user: self.user.as_deref(), mode: self.mode, size: self.size } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    Session,
    Transaction,
    Statement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings<'input> {
    pub database: &'input str,
    pub user: Option<&'input str> = None,
    pub mode: Mode = Mode::Transaction,
    pub size: NonZero<u32>,
}

#[derive(Debug, Clone, Copy)]
pub struct Request<'input> {
    pub server: &'input Observation<Server>,
    pub settings: Settings<'input>,
}

#[async_trait]
pub trait Pooler: Supplier<Pool> {
    async fn pools(&self, server: &str) -> Result<Vec<Observation<Pool>>, ProviderError>;
}

impl Resource for Pool {
    type Request<'input> = Request<'input>;
    type Change<'input> = Settings<'input>;

    fn compare(found: &Observation<Self>, wanted: &Settings<'_>, _: Provider) -> Standing { if found.observed.settings() == *wanted { Standing::Settled } else { Standing::Differs } }
}
