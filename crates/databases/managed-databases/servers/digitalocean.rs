use core::num::NonZero;
use std::collections::BTreeSet;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytesize::{GIB, MIB};
use jiff::Timestamp;
use reqwest::Method;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use secrecy::SecretString;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Answer, Collection, Team, marked, owner_tag};
use zirbana_accounts::http::stated;
use zirbana_accounts::{Location, Observation, Operation, Provider, ProviderError, Refusal, Replay, Submission};

use super::{Access, Backup, Capacity, Change, Connection, Endpoint, Engine, Login, Request, Restore, Role, Server, Source};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(crate) struct Cluster {
    pub id: Uuid,
    name: String,
    engine: String,
    version: Option<String>,
    size: Option<String>,
    num_nodes: Option<NonZero<u32>>,
    storage_size_mib: Option<u64>,
    region: String,
    status: Option<String>,
    private_network_uuid: Option<String>,
    tags: Option<Vec<String>>,
    rules: Option<Vec<Rule>>,
    connection: Option<Credentials>,
    private_connection: Option<Credentials>,
    standby_connection: Option<Credentials>,
    standby_private_connection: Option<Credentials>,
}

impl Cluster {
    pub(crate) fn engine(&self) -> Option<Engine> { [Engine::Postgres, Engine::Valkey].into_iter().find(|engine| slug(*engine) == self.engine) }
}

#[derive(Deserialize)]
struct Rule {
    #[serde(rename = "type")]
    kind: String,
    value: String,
}

impl From<Rule> for Source {
    fn from(rule: Rule) -> Self {
        match rule.kind.as_str() {
            "ip_addr" => Self::network(rule.value),
            "droplet" => Self::Machine(rule.value),
            "tag" => Self::Tag(rule.value),
            kind => Self::Other(format!("{kind}:{}", rule.value)),
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct Credentials {
    host: Option<String>,
    port: Option<u16>,
    ssl: Option<bool>,
    user: Option<String>,
    password: Option<SecretString>,
    pub database: Option<String>,
}

impl Credentials {
    pub(crate) fn endpoint(&self, role: Role, private: bool) -> Option<Endpoint> {
        let host = self.host.clone().filter(|host| !host.is_empty())?;
        let port = self.port.filter(|&port| port != 0)?;
        Some(Endpoint { host, port, role, private: Some(private), tls: self.ssl })
    }
}

#[derive(Deserialize)]
struct Taken {
    created_at: Timestamp,
    size_gigabytes: Option<Decimal>,
}

#[derive(Deserialize)]
struct Certificate {
    certificate: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Collection for Server {
    const LISTINGS: &'static [(&'static str, &'static [(&'static str, &'static str)])] = &[("databases", &[])];
    const TAGGED: Option<&'static str> = Some("database");
    const REPLAY: Replay = Replay::Name;

    fn observe(_: &Team, _: &str, native: Value) -> Result<Option<Observation<Self>>, ProviderError> {
        let cluster = PROVIDER.decode::<Cluster>(native)?;
        let connections = [
            (&cluster.connection, Role::Primary, false),
            (&cluster.private_connection, Role::Primary, true),
            (&cluster.standby_connection, Role::Replica, false),
            (&cluster.standby_private_connection, Role::Replica, true),
        ];
        let endpoints = connections.into_iter().filter_map(|(access, role, private)| access.as_ref()?.endpoint(role, private)).collect();
        let storage_bytes = cluster.storage_size_mib.and_then(|mib| mib.checked_mul(MIB)).and_then(NonZero::new);
        Ok(cluster.engine().map(|engine| {
            let observed = Self {
                engine,
                version: cluster.version,
                capacity: cluster.size.zip(cluster.num_nodes).map(|(size, nodes)| Capacity { size, nodes, storage_bytes }),
                state: cluster.status.clone(),
                role: Role::Primary,
                network: cluster.private_network_uuid,
                sources: cluster.rules.map(|rules| rules.into_iter().map(Source::from).collect()),
                endpoints,
                connection_name: None,
            };
            let (owner, location) = (marked(cluster.tags.iter().flatten()), Location { region: Some(cluster.region), zone: None });
            Observation { name: Some(cluster.name), location, ..Observation::new(cluster.id.to_string(), cluster.id.to_string(), owner, cluster.status.as_deref() == Some("online"), observed) }
        }))
    }

    async fn create(team: &Team, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let Capacity { size, nodes, storage_bytes } = request.capacity;
        request.administrator.is_none().ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("DigitalOcean issues the administrator")))?;
        let body = json!({
            "name": request.name,
            "engine": slug(request.engine),
            "version": request.version,
            "size": size,
            "num_nodes": nodes,
            "storage_size_mib": storage_bytes.map(|bytes| bytes.get().div_ceil(MIB)),
            "region": team.region()?,
            "private_network_uuid": request.network.map(|network| &network.id),
            "rules": (!request.sources.is_empty()).then(|| rules(request.sources)).transpose()?,
            "tags": [owner_tag(owner)],
            "backup_restore": request.restore.map(|restore| match restore {
                Restore::Backup { server, backup } => json!({ "database_name": server, "backup_created_at": backup }),
                Restore::Time { server, at } => json!({ "database_name": server, "backup_created_at": at }),
            }),
        });
        team.post::<Self>(&["databases"], body).await
    }

    async fn apply(team: &Team, found: &Observation<Self>, change: &Change<'_>) -> Result<Option<Operation>, ProviderError> {
        let (setting, body) = match change {
            Change::Resize(capacity) => {
                let held = found.observed.capacity.as_ref().and_then(|held| held.storage_bytes);
                let grown = capacity.storage_bytes.filter(|bytes| Some(*bytes) > held).map(|bytes| bytes.get().div_ceil(MIB));
                ("resize", json!({ "size": capacity.size, "num_nodes": capacity.nodes, "storage_size_mib": grown }))
            }
            Change::Admit(sources) => ("firewall", json!({ "rules": rules(sources)? })),
        };
        team.client.submit(Method::PUT, ["databases", &found.identity.id, setting], Some(&stated(body))).await.map(|()| None)
    }
}

#[async_trait]
impl Access for Team {
    async fn connection(&self, server: &Observation<Server>, private: bool) -> Result<Connection, ProviderError> {
        let id = &server.identity.id;
        let (found, issuer) = futures::join!(self.client.find::<Answer<Cluster>>(["databases", id]), self.client.get::<Answer<Certificate>>(["databases", id, "ca"], &[]));
        let cluster = found?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?.item;
        let unavailable = || PROVIDER.refuse(id, Refusal::State("the selected connection is not available"));
        let access = if private { cluster.private_connection } else { cluster.connection }.ok_or_else(unavailable)?;
        let endpoint = access.endpoint(Role::Primary, private).ok_or_else(unavailable)?;
        let certificate = STANDARD.decode(issuer?.item.certificate).map_err(ProviderError::sdk(PROVIDER, "decode the cluster's authority"))?;
        let authority = String::from_utf8(certificate).map_err(ProviderError::sdk(PROVIDER, "decode the cluster's authority"))?;
        Ok(Connection { endpoint, login: access.user.zip(access.password).map(|(user, password)| Login { user, password }), database: access.database, authority: Some(authority) })
    }

    async fn backups(&self, server: &Observation<Server>) -> Result<Vec<Backup>, ProviderError> {
        let taken = self.client.list::<Taken>(["databases", &server.identity.id, "backups"], []).await?;
        let describe = |backup: Taken| Backup {
            id: backup.created_at.to_string(),
            created_at: Some(backup.created_at),
            bytes: backup.size_gigabytes.and_then(|size| (size * Decimal::from(GIB)).to_u64()),
            ready: true,
        };
        Ok(taken.into_iter().map(describe).collect())
    }
}

fn rules(sources: &BTreeSet<Source>) -> Result<Value, ProviderError> {
    let rule = |source: &Source| match source {
        Source::Network(network) if network.prefix_len() == network.max_prefix_len() => Ok(json!({ "type": "ip_addr", "value": network.addr() })),
        Source::Network(network) => Ok(json!({ "type": "ip_addr", "value": network })),
        Source::Machine(id) => Ok(json!({ "type": "droplet", "value": id })),
        Source::Tag(tag) => Ok(json!({ "type": "tag", "value": tag })),
        Source::Other(rule) if let Some((kind, value)) = rule.split_once(':') => Ok(json!({ "type": kind, "value": value })),
        source => Err(PROVIDER.refuse(source, Refusal::Unsupported("DigitalOcean admits networks, Droplets and tags"))),
    };
    sources.iter().map(rule).collect()
}

const fn slug(engine: Engine) -> &'static str {
    match engine {
        Engine::Postgres => "pg",
        Engine::Valkey => "valkey",
    }
}
