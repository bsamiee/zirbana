use core::num::NonZero;
use std::collections::BTreeSet;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytesize::{GB, MIB};
use futures::future::OptionFuture;
use ipnet::IpNet;
use jiff::Timestamp;
use reqwest::Method;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use secrecy::SecretString;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{self, Answer, Team, marked, owner_tag};
use zirbana_accounts::http::stated;
use zirbana_accounts::{Kind, Location, Lookup, Observation, Operation, Provider, ProviderError, Refusal, Scope, Submission, Supplier};

use super::{Access, Backup, Capacity, Change, Connection, Endpoint, Engine, Login, Origin, Request, Role, Server, Software, Source, States};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Digitalocean;

const STATES: States = States { ready: &["online"], ended: &["decommissioned", "poweroff", "unhealthy"], deleting: &[] };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(crate) struct Cluster {
    pub id: String,
    name: String,
    pub engine: String,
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

#[derive(Deserialize)]
struct Rule {
    #[serde(rename = "type")]
    kind: String,
    value: String,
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
impl Kind<Team> for Server {
    type Native = Value;

    const ENDPOINT: digitalocean::Endpoint = digitalocean::Endpoint { collection: |_| "databases", listings: &[("databases", &[])], tagged_as: Some("database") };

    async fn observe(team: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        let cluster = PROVIDER.decode::<Cluster>(native)?;
        let trusted = match cluster.rules {
            None => team.client.find::<Answer<Option<Vec<Rule>>>>(["databases", &cluster.id, "firewall"]).await?.map(|answer| answer.item.unwrap_or_default()),
            stated => stated,
        };
        let sources = trusted.map(|rules| if rules.is_empty() { everyone() } else { rules.into_iter().map(source).collect() });
        let connections = [
            (&cluster.connection, Role::Primary, false),
            (&cluster.private_connection, Role::Primary, true),
            (&cluster.standby_connection, Role::Replica, false),
            (&cluster.standby_private_connection, Role::Replica, true),
        ];
        let endpoints = connections.into_iter().filter_map(|(access, role, private)| access.as_ref()?.endpoint(role, private)).collect();
        let (state, ready, failure) = STATES.read(cluster.status.as_deref());
        let storage_bytes = cluster.storage_size_mib.and_then(|mib| mib.checked_mul(MIB)).and_then(NonZero::new);
        let observed = Self {
            engine: engine(&cluster.engine),
            version: cluster.version,
            capacity: cluster.size.map(|size| Capacity { size, nodes: cluster.num_nodes, storage_bytes }),
            state,
            role: Role::Primary,
            network: cluster.private_network_uuid.filter(|network| !network.is_empty()),
            sources,
            endpoints,
            ..
        };
        let (owner, location) = (marked(cluster.tags.iter().flatten()), Location { region: Some(cluster.region), zone: None });
        Ok(Observation { name: Some(cluster.name), location, failure, ..Observation::new(&cluster.id, &cluster.id, owner, ready, observed) })
    }

    async fn create(team: &Team, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let Capacity { size, nodes, storage_bytes } = request.capacity;
        let (version, copied) = match request.origin {
            Origin::Empty { administrator: Some(login), .. } => Err(PROVIDER.refuse(&login.user, Refusal::Unsupported("DigitalOcean issues the administrator"))),
            Origin::Empty { version, .. } => Ok((version.map(str::to_owned), None)),
            Origin::Backup { server, backup } => original(team, server).await.map(|held| (held.observed.version.clone(), Some((held, backup.to_owned())))),
            Origin::Time { server, at } => original(team, server).await.map(|held| (held.observed.version.clone(), Some((held, at.to_string())))),
        }?;
        let sources = request.sources.or_else(|| copied.as_ref()?.0.observed.sources.as_ref());
        let body = json!({
            "name": request.name,
            "engine": slug(request.engine),
            "version": version,
            "size": size,
            "num_nodes": nodes.unwrap_or(NonZero::<u32>::MIN),
            "storage_size_mib": storage_bytes.map(|bytes| bytes.get().div_ceil(MIB)),
            "region": team.region()?,
            "private_network_uuid": request.network.map(|network| &network.id),
            "rules": sources.map(rules).transpose()?,
            "tags": [owner_tag(owner)],
            "backup_restore": copied.as_ref().map(|(held, at)| json!({ "database_name": held.name, "backup_created_at": at })),
        });
        team.post(&["databases"], body).await
    }

    async fn apply(team: &Team, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (setting, body) = match change {
            Change::Resize(capacity) => {
                let nodes = capacity.nodes.or_else(|| found.observed.capacity.as_ref()?.nodes);
                let grown = capacity.growth(found).map(|bytes| bytes.get().div_ceil(MIB));
                ("resize", json!({ "size": capacity.size, "num_nodes": nodes, "storage_size_mib": grown }))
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
        let issuer = (server.observed.engine != Software::Known(Engine::Valkey)).then(|| self.client.get::<Answer<Certificate>>(["databases", id, "ca"], &[]));
        let (found, issuer) = futures::join!(self.client.find::<Answer<Cluster>>(["databases", id]), OptionFuture::from(issuer));
        let cluster = found?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?.item;
        let selected = if private { cluster.private_connection } else { cluster.connection };
        let reachable = selected.and_then(|access| Some((access.endpoint(Role::Primary, private)?, access)));
        let (endpoint, access) = reachable.ok_or_else(|| PROVIDER.refuse(id, Refusal::State("the selected connection is not available")))?;
        let certificate = issuer.transpose()?.map(|answer| STANDARD.decode(answer.item.certificate)).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the cluster's authority"))?;
        let authority = certificate.map(String::from_utf8).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the cluster's authority"))?;
        Ok(Connection { endpoint, login: access.user.zip(access.password).map(|(user, password)| Login { user, password }), database: access.database, authority })
    }

    async fn backups(&self, server: &str) -> Result<Vec<Backup>, ProviderError> {
        let taken = self.client.list::<Taken>(["databases", server, "backups"], []).await?;
        let backups = taken.into_iter().map(|Taken { created_at, size_gigabytes }| Backup {
            id: created_at.to_string(),
            created_at: Some(created_at),
            bytes: size_gigabytes.and_then(|size| (size * Decimal::from(GB)).to_u64()),
            ready: true,
        });
        Ok(backups.collect())
    }
}

async fn original(team: &Team, id: &str) -> Result<Observation<Server>, ProviderError> { Supplier::<Server>::find(team, Lookup::Id(id)).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent)) }

fn everyone() -> BTreeSet<Source> { [Source::Network(IpNet::default())].into() }

fn source(Rule { kind, value }: Rule) -> Source {
    match kind.as_str() {
        "ip_addr" => Source::network(value),
        "droplet" => Source::Machine(value),
        "tag" => Source::Tag(value),
        _ => Source::Other(format!("{kind}:{value}")),
    }
}

fn rules(sources: &BTreeSet<Source>) -> Result<Value, ProviderError> {
    let rule = |source: &Source| match source {
        Source::Network(network) if network.prefix_len() == network.max_prefix_len() => Ok(json!({ "type": "ip_addr", "value": network.addr() })),
        Source::Network(network) => Ok(json!({ "type": "ip_addr", "value": network })),
        Source::Machine(id) => Ok(json!({ "type": "droplet", "value": id })),
        Source::Tag(tag) => Ok(json!({ "type": "tag", "value": tag })),
        Source::Other(rule) if let Some((kind, value)) = rule.split_once(':') => Ok(json!({ "type": kind, "value": value })),
        source => Err(PROVIDER.refuse(source, Refusal::Unsupported("DigitalOcean admits networks, Droplets, tags, Kubernetes clusters and apps"))),
    };
    (!sources.is_empty()).ok_or_else(|| PROVIDER.refuse("an empty set of sources", Refusal::Unsupported("a cluster without rules is open to every address")))?;
    if *sources == everyone() { Ok(json!([])) } else { sources.iter().map(rule).collect() }
}

pub(crate) fn engine(name: &str) -> Software { [Engine::Postgres, Engine::Valkey].into_iter().find(|&known| slug(known) == name).map_or_else(|| Software::Other(name.to_owned()), Software::Known) }

pub(crate) const fn slug(engine: Engine) -> &'static str {
    match engine {
        Engine::Postgres => "pg",
        Engine::Valkey => "valkey",
    }
}
