use core::num::NonZero;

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

#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Servers {
    #[cfg(feature = "aws")]
    Aws(Box<aws::Servers>),
    #[cfg(feature = "azure")]
    Azure(azure::Servers),
    #[cfg(feature = "digitalocean")]
    Digitalocean(digitalocean::Servers),
    #[cfg(feature = "google")]
    Google(google::Servers),
}

impl Servers {
    pub async fn read(&self, id: &str) -> Result<Option<Server>, ProviderError> {
        match self {
            #[cfg(feature = "aws")]
            Self::Aws(servers) => servers.read(id).await,
            #[cfg(feature = "azure")]
            Self::Azure(servers) => servers.read(id).await,
            #[cfg(feature = "digitalocean")]
            Self::Digitalocean(servers) => servers.read(id).await,
            #[cfg(feature = "google")]
            Self::Google(servers) => servers.read(id).await,
        }
    }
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
