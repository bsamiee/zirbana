use core::num::NonZero;
use std::collections::BTreeSet;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytesize::{GIB, MIB};
use futures::{StreamExt, TryStreamExt};
use jiff::Timestamp;
use reqwest::Method;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use secrecy::SecretString;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Replay, Submission, Supplier};

use super::{Access, Backup, Capacity, Change, Connection, Endpoint, Engine, Login, Request, Restore, Role, Server, Source};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Answer {
    database: Cluster,
}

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
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    rules: Option<Vec<Rule>>,
    connection: Option<Credentials>,
    private_connection: Option<Credentials>,
    standby_connection: Option<Credentials>,
    standby_private_connection: Option<Credentials>,
}

impl Cluster {
    pub(crate) fn engine(&self) -> Option<Engine> { [Engine::Postgres, Engine::Valkey].into_iter().find(|engine| slug(*engine) == self.engine) }

    fn observe(self) -> Option<Observation<Server>> {
        let (id, engine) = (self.id.to_string(), self.engine()?);
        let connections = [
            (&self.connection, Role::Primary, false),
            (&self.private_connection, Role::Primary, true),
            (&self.standby_connection, Role::Replica, false),
            (&self.standby_private_connection, Role::Replica, true),
        ];
        let endpoints = connections.into_iter().filter_map(|(access, role, private)| access.as_ref()?.endpoint(role, private)).collect();
        let owner = Owner::among(self.tags.iter().flatten().filter_map(|tag| tag.split_once(':')));
        let observed = Server {
            engine,
            version: self.version,
            capacity: self.size.zip(self.num_nodes).map(|(size, nodes)| Capacity { size, nodes, storage_bytes: self.storage_size_mib.and_then(|mib| mib.checked_mul(MIB)).and_then(NonZero::new) }),
            state: self.status.clone(),
            role: Role::Primary,
            network: self.private_network_uuid,
            sources: self.rules.map(|rules| rules.into_iter().map(Source::from).collect()),
            endpoints,
            connection_name: None,
        };
        let location = Location { region: Some(self.region), zone: None };
        Some(Observation { name: Some(self.name), location, ..Observation::new(id.clone(), id, owner, self.status.as_deref() == Some("online"), observed) })
    }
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

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Server> for Team {
    fn list(&self) -> Discovery<'_, Server> { self.client.rows::<Cluster>(["databases"], []).try_filter_map(|cluster| core::future::ready(Ok(cluster.observe()))).boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Server>>, ProviderError> {
        match lookup {
            Lookup::Owner(_) => lookup.select(PROVIDER, self.list()).await,
            Lookup::Id(id) => match cluster(self, id).await? {
                None => Ok(None),
                Some(cluster) => cluster.observe().map(Some).ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("the cluster runs another engine"))),
            },
        }
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let Capacity { size, nodes, storage_bytes } = request.capacity;
        request.administrator.is_none().ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("DigitalOcean issues the administrator")))?;
        let restored = match request.restore {
            None => None,
            Some(Restore::Backup { server, backup }) => Some(json!({ "database_name": server, "backup_created_at": backup })),
            Some(Restore::Time { server, at }) => Some(json!({ "database_name": server, "backup_created_at": at })),
        };
        let stated = [
            ("version", request.version.map(|version| json!(version))),
            ("private_network_uuid", request.network.map(|network| json!(network.id))),
            ("storage_size_mib", storage_bytes.map(|bytes| json!(bytes.get().div_ceil(MIB)))),
            ("backup_restore", restored),
            ("rules", (!request.sources.is_empty()).then(|| rules(request.sources)).transpose()?),
        ];
        let mut body = json!({ "name": request.name, "engine": slug(request.engine), "size": size, "num_nodes": nodes, "region": self.region()?, "tags": [format!("{}:{owner}", Owner::KEY)] });
        if let Some(fields) = body.as_object_mut() {
            fields.extend(stated.into_iter().filter_map(|(field, value)| Some((field.to_owned(), value?))));
        }
        self.client.write::<Answer>(Method::POST, ["databases"], &body).await.map(|answer| Submission::new(answer.database.id.to_string(), None))
    }

    async fn mark(&self, found: &Observation<Server>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.tag(&format!("{}:{owner}", Owner::KEY), "database", [found.identity.id.as_str()]).await.map(|()| None)
    }

    async fn apply(&self, found: &Observation<Server>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (id, kind, body) = match change {
            Change::Resize(capacity) => {
                let held = found.observed.capacity.as_ref().and_then(|held| held.storage_bytes);
                let mut body = json!({ "size": capacity.size, "num_nodes": capacity.nodes });
                if let (Some(bytes), Some(fields)) = (capacity.storage_bytes.filter(|bytes| Some(*bytes) > held), body.as_object_mut()) {
                    fields.insert("storage_size_mib".to_owned(), json!(bytes.get().div_ceil(MIB)));
                }
                (&found.identity.id, "resize", body)
            }
            Change::Admit(sources) => (&found.identity.id, "firewall", json!({ "rules": rules(sources)? })),
        };
        self.client.submit(Method::PUT, ["databases", id, kind], Some(&body)).await.map(|()| None)
    }

    async fn delete(&self, found: &Observation<Server>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.client.delete(["databases", &found.identity.id]).await.map(|()| None) }
}

#[async_trait]
impl Access for Team {
    async fn connection(&self, server: &Observation<Server>, private: bool) -> Result<Connection, ProviderError> {
        #[derive(Deserialize)]
        struct Authority {
            ca: Certificate,
        }

        #[derive(Deserialize)]
        struct Certificate {
            certificate: String,
        }

        let id = &server.identity.id;
        let (found, issuer) = futures::join!(cluster(self, id), self.client.get::<Authority>(["databases", id, "ca"], &[]));
        let found = found?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
        let access = if private { found.private_connection } else { found.connection };
        let unavailable = || PROVIDER.refuse(id, Refusal::State("the selected connection is not available"));
        let access = access.ok_or_else(unavailable)?;
        let endpoint = access.endpoint(Role::Primary, private).ok_or_else(unavailable)?;
        let certificate = STANDARD.decode(issuer?.ca.certificate).map_err(ProviderError::sdk(PROVIDER, "decode the cluster's authority"))?;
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

async fn cluster(team: &Team, id: &str) -> Result<Option<Cluster>, ProviderError> { Ok(team.client.find::<Answer>(["databases", id]).await?.map(|answer| answer.database)) }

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
