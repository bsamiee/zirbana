use core::num::NonZero;
use std::collections::BTreeSet;

use async_trait::async_trait;
use base64::prelude::BASE64_STANDARD;
use bytesize::{GB, MIB};
use futures::future::OptionFuture;
use jiff::Timestamp;
use reqwest::Method;
use rust_decimal::{Decimal, prelude::ToPrimitive};
use secrecy::SecretString;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{self, Answer, Team, marked, owner_tag};
use zirbana_accounts::{Kind, Location, Lookup, Observation, Operation, Provider, ProviderError, Refusal, Scope, Submission, Supplier, http::stated};

use super::{Access, Backup, Capacity, Change, Connection, Endpoint, Engine, Login, Origin, Request, Role, Server, Software, Source, State, access_rules};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(crate) struct Cluster {
    pub(crate) id: String,
    name: String,
    pub(crate) engine: String,
    version: Option<String>,
    size: Option<String>,
    num_nodes: Option<NonZero<u32>>,
    storage_size_mib: Option<u64>,
    pub(crate) region: String,
    status: Option<String>,
    private_network_uuid: Option<String>,
    tags: Option<Vec<String>>,
    rules: Option<Vec<FirewallRule>>,
    connection: Option<Credentials>,
    private_connection: Option<Credentials>,
    standby_connection: Option<Credentials>,
    standby_private_connection: Option<Credentials>,
}

#[derive(Deserialize)]
struct FirewallRule {
    #[serde(rename = "type")]
    kind: String,
    value: String,
}

impl From<FirewallRule> for Source {
    fn from(FirewallRule { kind, value }: FirewallRule) -> Self {
        match kind.as_str() {
            "ip_addr" => Self::parse_network(value),
            "droplet" => Self::Machine(value),
            "tag" => Self::Tag(value),
            _ => Self::Other(format!("{kind}:{value}")),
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
    pub(crate) database: Option<String>,
}

impl Credentials {
    pub(crate) fn endpoint(&self, role: Role, private: bool) -> Option<Endpoint> {
        let host = self.host.as_ref().filter(|host| !host.is_empty())?.clone();
        let port = self.port.filter(|&port| port != 0)?;
        Some(Endpoint { host, port, role, private: Some(private), tls: self.ssl })
    }
}

#[derive(Deserialize)]
struct BackupRecord {
    created_at: Timestamp,
    size_gigabytes: Option<Decimal>,
}

#[derive(Deserialize)]
struct Certificate {
    certificate: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Team> for Server {
    type Native = Value;

    const ENDPOINT: digitalocean::Endpoint = digitalocean::Endpoint { collection: |_| "databases", listings: &[("databases", &[])], tagged_as: Some("database") };

    async fn observe(team: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        let cluster = Provider::Digitalocean.decode::<Cluster>(native)?;
        let ready = cluster.status.as_deref() == Some("online");
        let firewall = match cluster.rules {
            None if ready => team.client.find::<Answer<Option<Vec<FirewallRule>>>>(["databases", &cluster.id, "firewall"]).await?.map(|answer| answer.item.unwrap_or_default()),
            stated => stated,
        };
        let sources = firewall.map(|rules| if rules.is_empty() { [Source::EVERYONE].into() } else { rules.into_iter().map(Source::from).collect() });
        let connections = [
            (&cluster.connection, Role::Primary, false),
            (&cluster.private_connection, Role::Primary, true),
            (&cluster.standby_connection, Role::Replica, false),
            (&cluster.standby_private_connection, Role::Replica, true),
        ];
        let endpoints = connections.into_iter().filter_map(|(access, role, private)| access.as_ref()?.endpoint(role, private)).collect();
        let storage_bytes = cluster.storage_size_mib.and_then(|mib| mib.checked_mul(MIB)).and_then(NonZero::new);
        let observed = Self {
            engine: [Engine::Postgres, Engine::Valkey].into_iter().find(|&known| slug(known) == cluster.engine).map_or(Software::Other(cluster.engine), Software::Known),
            version: cluster.version,
            capacity: cluster.size.map(|size| Capacity { size, nodes: cluster.num_nodes, storage_bytes }),
            state: cluster.status.map(State::Native),
            role: Role::Primary,
            network: cluster.private_network_uuid.filter(|network| !network.is_empty()),
            sources,
            endpoints,
            ..
        };
        let (owner, location) = (marked(cluster.tags.iter().flatten()), Location { region: Some(cluster.region), zone: None });
        Ok(Observation { name: Some(cluster.name), location, ..Observation::new(&cluster.id, &cluster.id, owner, ready, observed) })
    }

    async fn create(team: &Team, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let Capacity { size, nodes, storage_bytes } = request.capacity;
        let (version, firewall, restore) = match request.origin {
            Origin::Empty { administrator: Some(login), .. } => Err(Provider::Digitalocean.refuse(&login.user, Refusal::Unsupported("DigitalOcean issues the administrator"))),
            Origin::Empty { version, .. } => Ok((version.map(str::to_owned), request.sources.map(rules).transpose()?, None)),
            Origin::Restored { server, point } => {
                let servers: &dyn Supplier<Self> = team;
                let held = servers.read(Lookup::Id(server)).await?.ok_or_else(|| Provider::Digitalocean.refuse(server, Refusal::Absent))?;
                held.observed.runs(request.engine, None).ok_or_else(|| Provider::Digitalocean.refuse(server, Refusal::Unsupported("a restored cluster keeps its engine")))?;
                let name = held.name.ok_or_else(|| ProviderError::incomplete(Provider::Digitalocean, server))?;
                let sources = request.sources.or(held.observed.sources.as_ref()).ok_or_else(|| ProviderError::incomplete(Provider::Digitalocean, server))?;
                Ok((held.observed.version, Some(rules(sources)?), Some(json!({ "database_name": name, "backup_created_at": point.timestamp_text() }))))
            }
        }?;
        let body = json!({
            "name": request.name,
            "engine": slug(request.engine),
            "version": version,
            "size": size,
            "num_nodes": nodes.unwrap_or(NonZero::<u32>::MIN),
            "storage_size_mib": storage_bytes.map(|bytes| bytes.get().div_ceil(MIB)),
            "region": team.region()?,
            "private_network_uuid": request.network.map(|network| &network.id),
            "rules": firewall,
            "tags": [owner_tag(owner)],
            "backup_restore": restore,
        });
        team.post(&["databases"], body).await
    }

    async fn apply(team: &Team, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (setting, body) = match change {
            Change::Resize(capacity) => {
                let nodes = capacity.nodes.or_else(|| found.observed.capacity.as_ref()?.nodes);
                let grown = capacity.increased_storage(found.observed.capacity.as_ref()).map(|bytes| bytes.get().div_ceil(MIB));
                ("resize", json!({ "size": capacity.size, "num_nodes": nodes, "storage_size_mib": grown }))
            }
            Change::Admit(sources) => ("firewall", json!({ "rules": rules(sources)? })),
            Change::ManageAdministrator => return Err(Provider::Digitalocean.refuse(&found.identity.id, Refusal::Unsupported("managed administrator credentials"))),
        };
        team.client.submit(Method::PUT, ["databases", &found.identity.id, setting], Some(&stated(body))).await.map(|()| None)
    }
}

#[async_trait]
impl Access for Team {
    async fn sign_in(&self, server: &Observation<Server>, connection: Connection) -> Result<Connection, ProviderError> {
        let id = &server.identity.id;
        let issuer = (server.observed.engine != Software::Known(Engine::Valkey)).then(|| self.client.get::<Answer<Certificate>>(["databases", id, "ca"], &[]));
        let (found, issuer) = futures::join!(self.client.find::<Answer<Cluster>>(["databases", id]), OptionFuture::from(issuer));
        let cluster = found?.ok_or_else(|| Provider::Digitalocean.refuse(id, Refusal::Absent))?.item;
        let selected = if connection.endpoint.private == Some(true) { cluster.private_connection } else { cluster.connection };
        let Credentials { user, password, database, .. } = selected.ok_or_else(|| Provider::Digitalocean.refuse(id, Refusal::State("the selected connection is not available")))?;
        let certificate = issuer
            .transpose()?
            .map(|answer| base64::Engine::decode(&BASE64_STANDARD, answer.item.certificate))
            .transpose()
            .map_err(ProviderError::sdk(Provider::Digitalocean, "decode the cluster's authority"))?;
        let authority = certificate.map(String::from_utf8).transpose().map_err(ProviderError::sdk(Provider::Digitalocean, "decode the cluster's authority"))?;
        Ok(Connection { login: user.zip(password).map(|(user, password)| Login { user, password }), database, authority, ..connection })
    }

    async fn backups(&self, server: &str) -> Result<Vec<Backup>, ProviderError> {
        let listed = self.client.list::<BackupRecord>(["databases", server, "backups"], []).await?;
        let backups = listed.into_iter().map(|BackupRecord { created_at, size_gigabytes }| Backup {
            id: created_at.to_string(),
            created_at: Some(created_at),
            bytes: size_gigabytes.and_then(|size| (size * Decimal::from(GB)).to_u64()),
            ready: true,
        });
        Ok(backups.collect())
    }
}

fn rules(sources: &BTreeSet<Source>) -> Result<Value, ProviderError> {
    let rule = |source: &Source| {
        let (kind, value) = match source {
            Source::Network(network) if network.prefix_len() == network.max_prefix_len() => ("ip_addr", network.addr().to_string()),
            Source::Network(network) => ("ip_addr", network.to_string()),
            Source::Machine(id) => ("droplet", id.clone()),
            Source::Tag(tag) => ("tag", tag.clone()),
            Source::Other(rule) => rule.split_once(':').map(|(kind, value)| (kind, value.to_owned()))?,
            Source::SecurityGroup(_) => return None,
        };
        Some(json!({ "type": kind, "value": value }))
    };
    (!sources.is_empty()).ok_or_else(|| Provider::Digitalocean.refuse("an empty set of sources", Refusal::Unsupported("a cluster without rules is open to every address")))?;
    if sources.iter().eq([&Source::EVERYONE]) {
        Ok(json!([]))
    } else {
        access_rules(sources, Provider::Digitalocean, "DigitalOcean admits networks, Droplets, tags, Kubernetes clusters and apps", rule)
    }
}

pub(crate) const fn slug(engine: Engine) -> &'static str {
    match engine {
        Engine::Postgres => "pg",
        Engine::Valkey => "valkey",
    }
}
