use core::num::NonZero;

use async_trait::async_trait;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Provider, ProviderError};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub mod aws;
#[cfg(feature = "azure")]
pub mod azure;
#[cfg(feature = "digitalocean")]
pub mod digitalocean;
#[cfg(feature = "google")]
pub mod google;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait ServerProvider: Send + Sync {
    async fn read(&self, id: &str) -> Result<Option<Server>, ProviderError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub enum Engine {
    #[display("PostgreSQL")]
    Postgres,
    Valkey,
}

#[derive(Debug, Clone, Copy)]
pub struct ServerSpec<'input> {
    pub name: &'input str,
    pub engine: Engine,
    pub version: Option<&'input str>,
    pub size: &'input str,
    pub nodes: NonZero<u32>,
    pub network: Option<&'input str>,
    pub storage_bytes: Option<NonZero<u64>>,
}

impl ServerSpec<'_> {
    #[must_use]
    pub fn matches_engine(&self, server: &Server) -> bool { self.name == server.name && self.engine == server.engine && self.matches_version(server.version.as_deref()) }

    pub(crate) fn matches_version(&self, actual: Option<&str>) -> bool {
        self.version.is_none_or(|version| actual.is_some_and(|actual| actual == version || actual.strip_prefix(version).is_some_and(|suffix| suffix.starts_with('.'))))
    }

    #[must_use]
    pub fn matches_capacity(&self, server: &Server) -> bool {
        server.size.as_deref() == Some(self.size) && server.nodes == Some(self.nodes) && self.storage_bytes.is_none_or(|wanted| server.storage_bytes.is_some_and(|present| present >= wanted))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Server {
    pub provider: Provider,
    pub id: String,
    pub immutable_id: Option<String>,
    pub name: String,
    pub engine: Engine,
    pub version: Option<String>,
    pub size: Option<String>,
    pub nodes: Option<NonZero<u32>>,
    pub storage_bytes: Option<NonZero<u64>>,
    pub region: String,
    pub zone: Option<String>,
    pub ready: bool,
    pub state: Option<String>,
    pub role: Role,
    pub high_availability: Option<bool>,
    pub endpoints: Vec<Endpoint>,
    pub connection_name: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Role {
    Primary,
    Replica,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    pub role: Role,
    pub private: Option<bool>,
    pub tls: Option<bool>,
}

#[derive(Debug)]
pub struct Connection {
    pub endpoint: Endpoint,
    pub user: String,
    pub password: SecretString,
    pub database: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(any(feature = "azure", feature = "google"))]
const fn postgres_endpoint(host: String, role: Role, private: Option<bool>) -> Endpoint { Endpoint { host, port: 5432, role, private, tls: None } }

fn mismatch(provider: Provider, id: &str, location: &str) -> ProviderError {
    ProviderError::sdk(provider, "match the database server")(format!("{id} does not identify a supported database server in {location}"))
}
