use core::num::NonZero;
use std::collections::BTreeMap;

use url::Host;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana_postgres::connection::{Pool, Tls};
use zirbana_postgres::installation::POOLER;
use zirbana_reachability::paths::{self, Socket, Transport, Trust};

use super::{certificate, origin};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, strum::EnumTryAs)]
pub enum Endpoint {
    Database(DatabaseEndpoint),
    KeyValue(zirbana_valkey::Endpoint),
    Bucket(zirbana_object_storage::Endpoint),
}

impl Endpoint {
    #[must_use]
    pub fn new(category: ServiceKind, reached: &BTreeMap<String, paths::Endpoint>) -> Option<Self> {
        let is_assigned = reached.values().all(|endpoint| endpoint.socket.is_some());
        let (_, server) = reached.iter().find(|(name, _)| *name != POOLER).filter(|_| is_assigned)?;
        let (Socket { host, port }, transport) = (server.socket.clone()?, &server.transport);
        match category {
            ServiceKind::Queue | ServiceKind::Resource(ResourceKind::Postgres | ResourceKind::Stream) => {
                let tls = match transport {
                    Transport::Plain => Tls::Disabled,
                    Transport::Tls(Trust::Unverified) => Tls::Require,
                    Transport::Tls(Trust::Public) => Tls::PublicRoots,
                    Transport::Tls(Trust::Authority(authority)) => Tls::Authority(authority.clone()),
                    Transport::Tls(Trust::Server(authority)) => Tls::Server(authority.clone()),
                };
                let pooler = reached.get(POOLER).and_then(|pooler| pooler.socket.clone());
                Some(Self::Database(DatabaseEndpoint { host, port, tls, pool: pooler.map(|Socket { host, port }| Pool::PgBouncer { host, port }) }))
            }
            ServiceKind::Resource(ResourceKind::Cache | ResourceKind::Kv) => {
                let tls = match transport {
                    Transport::Plain => zirbana_valkey::Tls::Disabled,
                    Transport::Tls(Trust::Unverified) => zirbana_valkey::Tls::Unverified,
                    Transport::Tls(Trust::Public) => zirbana_valkey::Tls::Platform,
                    Transport::Tls(Trust::Authority(authority) | Trust::Server(authority)) => zirbana_valkey::Tls::Authority(authority.clone()),
                };
                Some(Self::KeyValue(zirbana_valkey::Endpoint { host, port, tls }))
            }
            ServiceKind::Resource(ResourceKind::Bucket) => {
                let endpoint = zirbana_object_storage::Endpoint::compatible(&origin(transport, &host, port), zirbana_object_storage::REGION);
                Some(Self::Bucket(zirbana_object_storage::Endpoint { authority: certificate(transport).map(str::to_owned), ..endpoint }))
            }
            ServiceKind::Resource(ResourceKind::Identity) | ServiceKind::ReverseProxy | ServiceKind::Process => None,
        }
    }

    pub(super) const fn socket(&self) -> Option<(&Host<String>, NonZero<u16>)> {
        match self {
            Self::Database(DatabaseEndpoint { host, port, .. }) | Self::KeyValue(zirbana_valkey::Endpoint { host, port, .. }) => Some((host, *port)),
            Self::Bucket(_) => None,
        }
    }

    pub(super) fn is_encrypted(&self) -> bool {
        match self {
            Self::Database(endpoint) => endpoint.tls != Tls::Disabled,
            Self::KeyValue(endpoint) => endpoint.tls != zirbana_valkey::Tls::Disabled,
            Self::Bucket(endpoint) => endpoint.url.starts_with("https:"),
        }
    }

    pub(super) fn authority(&self) -> Option<&str> {
        match self {
            Self::Database(endpoint) => endpoint.tls.authority(),
            Self::KeyValue(zirbana_valkey::Endpoint { tls: zirbana_valkey::Tls::Authority(authority), .. }) => Some(authority),
            Self::Bucket(endpoint) => endpoint.authority.as_deref(),
            Self::KeyValue(zirbana_valkey::Endpoint { tls: zirbana_valkey::Tls::Disabled | zirbana_valkey::Tls::Platform | zirbana_valkey::Tls::Unverified, .. }) => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DatabaseEndpoint {
    pub host: Host<String>,
    pub port: NonZero<u16>,
    pub tls: Tls,
    pub pool: Option<Pool>,
}

impl DatabaseEndpoint {
    #[must_use]
    pub fn alike(servers: Vec<Vec<Self>>) -> Option<Vec<Self>> {
        let is_common = |tls: &Tls| servers.iter().all(|offered| offered.iter().any(|endpoint| endpoint.tls == *tls));
        let common = servers.first().map_or(Some(Tls::Disabled), |offered| offered.iter().map(|endpoint| &endpoint.tls).find(|tls| is_common(tls)).cloned())?;
        servers.into_iter().map(|offered| offered.into_iter().find(|endpoint| endpoint.tls == common)).collect()
    }
}
