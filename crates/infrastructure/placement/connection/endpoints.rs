use core::num::NonZero;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use url::Host;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana_postgres::connection::Pool;
use zirbana_postgres::installation::POOLER;
use zirbana_reachability::paths::{self, Transport};

use super::origin;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, strum::EnumTryAs)]
pub enum Endpoint {
    Database(DatabaseEndpoint),
    KeyValue(zirbana_valkey::Endpoint),
    Bucket(zirbana_object_storage::Endpoint),
}

impl Endpoint {
    pub fn new(category: ServiceKind, reached: &BTreeMap<String, paths::Endpoint>) -> Option<Self> {
        let is_assigned = reached.values().all(|endpoint| endpoint.socket().is_some());
        let (_, server) = reached.iter().find(|(name, _)| *name != POOLER).filter(|_| is_assigned)?;
        let ((host, port), transport) = (server.socket()?, &server.transport);
        match category {
            ServiceKind::Queue | ServiceKind::Resource(ResourceKind::Postgres | ResourceKind::Stream) => {
                let pool = reached.get(POOLER).and_then(paths::Endpoint::socket).map(|(host, port)| Pool::Shared { host: host.clone(), port });
                Some(Self::Database(DatabaseEndpoint { host: host.clone(), port, tls: transport.clone(), pool }))
            }
            ServiceKind::Resource(ResourceKind::Cache | ResourceKind::Kv) => Some(Self::KeyValue(zirbana_valkey::Endpoint { host: host.clone(), port, transport: transport.clone() })),
            ServiceKind::Resource(ResourceKind::Bucket) => {
                let endpoint = zirbana_object_storage::Endpoint::new(&origin(transport, host, port), zirbana_object_storage::REGION);
                Some(Self::Bucket(zirbana_object_storage::Endpoint { authority: transport.authority().map(str::to_owned), ..endpoint }))
            }
            ServiceKind::Resource(ResourceKind::Identity) | ServiceKind::ReverseProxy | ServiceKind::Process => None,
        }
    }

    pub(super) const fn server(&self) -> Result<(&Host<String>, NonZero<u16>, &Transport), &zirbana_object_storage::Endpoint> {
        match self {
            Self::Database(DatabaseEndpoint { host, port, tls: transport, .. }) | Self::KeyValue(zirbana_valkey::Endpoint { host, port, transport }) => Ok((host, *port, transport)),
            Self::Bucket(endpoint) => Err(endpoint),
        }
    }

    pub(super) fn is_encrypted(&self) -> bool { self.server().map_or_else(|bucket| bucket.url.starts_with("https:"), |(.., transport)| *transport != Transport::Plain) }
    pub(super) fn authority(&self) -> Option<&str> { self.server().map_or_else(|bucket| bucket.authority.as_deref(), |(.., transport)| transport.authority()) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatabaseEndpoint {
    pub host: Host<String>,
    pub port: NonZero<u16>,
    pub tls: Transport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool: Option<Pool> = None,
}

impl DatabaseEndpoint {
    pub fn alike(servers: Vec<Vec<Self>>) -> Option<Vec<Self>> {
        let is_common = |tls: &Transport| servers.iter().all(|offered| offered.iter().any(|endpoint| endpoint.tls == *tls));
        let common = servers.first().map_or(Some(Transport::Plain), |offered| offered.iter().map(|endpoint| &endpoint.tls).find(|tls| is_common(tls)).cloned())?;
        servers.into_iter().map(|offered| offered.into_iter().find(|endpoint| endpoint.tls == common)).collect()
    }
}
