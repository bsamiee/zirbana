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
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{self, Answer, Team, marked, owner_tag};
use zirbana_accounts::http::stated;
use zirbana_accounts::{Kind, Location, Observation, Operation, Provider, ProviderError, Refusal, Scope, Submission};

use super::{Access, Backup, Capacity, Change, Connection, Endpoint, Engine, Login, Network, Origin, Request, Role, Server, Source, State};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default, Deserialize)]
pub(crate) struct Cluster {
    pub id: String,
    name: String,
    pub engine: String,
    version: Option<String>,
    size: Option<String>,
    num_nodes: Option<NonZero<u32>>,
    storage_size_mib: Option<u64>,
    pub region: String,
    status: Option<String>,
    private_network_uuid: Option<String>,
    tags: Option<Vec<String>>,
    rules: Option<Vec<Rule>>,
    #[serde(flatten)]
    connections: Connections,
}

#[derive(Serialize, Deserialize)]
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

#[derive(Default, Deserialize)]
pub(crate) struct Connections {
    #[serde(rename = "connection")]
    pub public: Option<Credentials>,
    #[serde(rename = "private_connection")]
    private: Option<Credentials>,
    #[serde(rename = "standby_connection")]
    standby: Option<Credentials>,
    #[serde(rename = "standby_private_connection")]
    private_standby: Option<Credentials>,
}

impl Connections {
    pub(crate) fn endpoints(&self) -> Vec<Endpoint> {
        let held = [(&self.public, Role::Primary, false), (&self.private, Role::Primary, true), (&self.standby, Role::Replica, false), (&self.private_standby, Role::Replica, true)];
        held.into_iter().filter_map(|(access, role, private)| access.as_ref()?.endpoint(role, private)).collect()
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
    fn endpoint(&self, role: Role, private: bool) -> Option<Endpoint> {
        let host = self.host.clone().filter(|host| !host.is_empty())?;
        let port = self.port.filter(|&port| port != 0)?;
        Some(Endpoint { host, port, role, private: Some(private), tls: self.ssl })
    }
}

#[derive(Deserialize)]
struct Backups {
    backups: Option<Vec<Taken>>,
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
        let (id, is_online) = (cluster.id, cluster.status.as_deref() == Some("online"));
        let (owner, location) = (marked(cluster.tags.iter().flatten()), Location { region: Some(cluster.region), zone: None });
        let (engine, edition) = engine(&cluster.engine);
        let storage_bytes = cluster.storage_size_mib.and_then(|mib| mib.checked_mul(MIB)).and_then(NonZero::new);
        let admitted = trusted(team, &id, cluster.rules).await?.map(|rules| match rules.as_slice() {
            [] => [Source::Network(IpNet::default())].into(),
            _ => rules.into_iter().map(Source::from).collect(),
        });
        let observed = Self {
            engine,
            edition: edition.map(str::to_owned),
            version: cluster.version,
            capacity: cluster.size.map(|size| Capacity { size, nodes: cluster.num_nodes, storage_bytes }),
            state: cluster.status.map(State::Native),
            role: Role::Primary,
            zone: None,
            network: cluster.private_network_uuid.filter(|network| !network.is_empty()),
            sources: admitted,
            endpoints: cluster.connections.endpoints(),
            connection_name: None,
        };
        Ok(Observation { name: Some(cluster.name), location, ..Observation::new(id.clone(), id, owner, is_online, observed) })
    }

    async fn create(team: &Team, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let Capacity { size, nodes, storage_bytes } = request.capacity;
        let (region, admitted) = (team.region()?, request.sources.map(rules).transpose()?);
        let network = match request.network {
            Some(Network { dns_zone: Some(zone), .. }) => Err(PROVIDER.refuse(zone, Refusal::Unsupported("DigitalOcean names a cluster in its own DNS zone"))),
            network => Ok(network.map(|network| network.id.clone())),
        }?;
        let (source, at) = match request.origin {
            Origin::Empty { administrator: Some(login), .. } => Err(PROVIDER.refuse(&login.user, Refusal::Unsupported("DigitalOcean issues the administrator"))),
            Origin::Empty { edition, version, .. } => Ok((Cluster { engine: slug(&request.engine, edition), version: version.map(str::to_owned), ..Cluster::default() }, None)),
            Origin::Backup { server, backup } => copied(team, &request, server).await.map(|source| (source, Some(backup.to_owned()))),
            Origin::Time { server, at } => copied(team, &request, server).await.map(|source| (source, Some(at.to_string()))),
        }?;
        let body = json!({
            "name": request.name,
            "engine": source.engine,
            "version": source.version,
            "size": size,
            "num_nodes": nodes.unwrap_or(NonZero::<u32>::MIN),
            "storage_size_mib": storage_bytes.map(|bytes| bytes.get().div_ceil(MIB)).or(source.storage_size_mib),
            "region": region,
            "private_network_uuid": network.or(source.private_network_uuid),
            "rules": admitted.or(source.rules),
            "tags": [owner_tag(owner)],
            "backup_restore": at.map(|at| json!({ "database_name": source.name, "backup_created_at": at })),
        });
        team.client.write::<Answer<Cluster>>(Method::POST, ["databases"], &stated(body)).await.map(|made| Submission::new(made.item.id, None))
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
        let (id, Server { engine, edition, .. }) = (&server.identity.id, &server.observed);
        let is_publicly_trusted = edition.is_some() || *engine == Engine::Valkey;
        let issuer = (!is_publicly_trusted).then(|| self.client.get::<Answer<Certificate>>(["databases", id, "ca"], &[]));
        let (found, issuer) = futures::join!(cluster(self, id), OptionFuture::from(issuer));
        let Connections { public, private: internal, .. } = found?.connections;
        let unavailable = || PROVIDER.refuse(id, Refusal::State("the selected connection is not available"));
        let access = if private { internal } else { public }.ok_or_else(unavailable)?;
        let endpoint = access.endpoint(Role::Primary, private).ok_or_else(unavailable)?;
        let certificate = issuer.transpose()?.map(|answer| STANDARD.decode(answer.item.certificate)).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the cluster's authority"))?;
        let authority = certificate.map(String::from_utf8).transpose().map_err(ProviderError::sdk(PROVIDER, "decode the cluster's authority"))?;
        Ok(Connection { endpoint, login: access.user.zip(access.password).map(|(user, password)| Login { user, password }), database: access.database, authority })
    }

    async fn backups(&self, server: &str) -> Result<Vec<Backup>, ProviderError> {
        let taken = self.client.find::<Backups>(["databases", server, "backups"]).await?.and_then(|answer| answer.backups);
        let describe = |backup: Taken| Backup {
            id: backup.created_at.to_string(),
            created_at: Some(backup.created_at),
            bytes: backup.size_gigabytes.and_then(|size| (size * Decimal::from(GB)).to_u64()),
            ready: true,
        };
        Ok(taken.into_iter().flatten().map(describe).collect())
    }
}

async fn cluster(team: &Team, id: &str) -> Result<Cluster, ProviderError> {
    team.client.find::<Answer<Cluster>>(["databases", id]).await?.map(|answer| answer.item).ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))
}

async fn trusted(team: &Team, id: &str, held: Option<Vec<Rule>>) -> Result<Option<Vec<Rule>>, ProviderError> {
    match held {
        Some(rules) => Ok(Some(rules)),
        None => Ok(team.client.find::<Answer<Option<Vec<Rule>>>>(["databases", id, "firewall"]).await?.map(|answer| answer.item.unwrap_or_default())),
    }
}

async fn copied(team: &Team, request: &Request<'_>, server: &str) -> Result<Cluster, ProviderError> {
    let source = cluster(team, server).await?;
    (engine(&source.engine).0 == request.engine).ok_or_else(|| PROVIDER.refuse(server, "it runs another engine than the request names"))?;
    let storage_size_mib = source.storage_size_mib.filter(|_| source.size.as_ref() == Some(&request.capacity.size));
    let private_network_uuid = source.private_network_uuid.filter(|_| team.location.region.as_ref() == Some(&source.region));
    let rules = match request.sources {
        Some(_) => None,
        None => trusted(team, server, source.rules).await?,
    };
    Ok(Cluster { storage_size_mib, private_network_uuid, rules, ..source })
}

fn rules(sources: &BTreeSet<Source>) -> Result<Vec<Rule>, ProviderError> {
    let rule = |source: &Source| {
        let admitted = match source {
            Source::Network(IpNet::V4(network)) if network.prefix_len() == network.max_prefix_len() => Ok(("ip_addr", network.addr().to_string())),
            Source::Network(IpNet::V4(network)) => Ok(("ip_addr", network.to_string())),
            Source::Network(IpNet::V6(_)) => Err("DigitalOcean admits IPv4 networks alone to a cluster"),
            Source::Machine(id) => Ok(("droplet", id.clone())),
            Source::Tag(tag) => Ok(("tag", tag.clone())),
            Source::Other(rule) if let Some((kind, value)) = rule.split_once(':') => Ok((kind, value.to_owned())),
            Source::Other(_) | Source::SecurityGroup(_) => Err("DigitalOcean admits networks, Droplets, tags, Kubernetes clusters and apps"),
        };
        admitted.map(|(kind, value)| Rule { kind: kind.to_owned(), value }).map_err(|reason| PROVIDER.refuse(source, Refusal::Unsupported(reason)))
    };
    match (sources.first(), sources.len()) {
        (None, _) => Err(PROVIDER.refuse("an empty set of sources", Refusal::Unsupported("a cluster without rules is open to every address, so it cannot admit nobody"))),
        (Some(Source::Network(network)), 1) if *network == IpNet::default() => Ok(Vec::new()),
        _ => sources.iter().map(rule).collect(),
    }
}

pub(crate) fn engine(native: &str) -> (Engine, Option<&str>) {
    let (edition, name) = native.split_once('_').map_or((None, native), |(edition, name)| (Some(edition), name));
    let known = [Engine::Postgres, Engine::Valkey].into_iter().find(|known| slug(known, None) == name);
    (known.unwrap_or_else(|| Engine::Other(name.to_owned())), edition)
}

pub(crate) fn slug(engine: &Engine, edition: Option<&str>) -> String {
    let name = match engine {
        Engine::Postgres => "pg",
        Engine::Valkey => "valkey",
        Engine::Other(name) => name,
    };
    edition.map_or_else(|| name.to_owned(), |edition| format!("{edition}_{name}"))
}
