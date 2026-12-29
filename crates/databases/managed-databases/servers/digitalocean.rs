use core::{iter, num::NonZero, ops::RangeInclusive, time::Duration};
use std::collections::BTreeSet;

use async_trait::async_trait;
use base64::prelude::BASE64_STANDARD;
use bytesize::{GB, MIB};
use futures::{StreamExt, TryStreamExt, future::join_all, stream};
use ipnet::IpNet;
use jiff::{SignedDuration, Timestamp};
use reqwest::Method;
use rust_decimal::{Decimal, prelude::ToPrimitive};
use secrecy::SecretString;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{self, Answer, Team, marked, owner_tag};
use zirbana_accounts::{Kind, Location, Lookup, Natives, Observation, Operation, Provider, ProviderError, Refusal, Scope, Submission, Supplier, http::omit_nulls};

use super::{
    Access, AdministratorSource, Backup, Capabilities, Capacity, Change, EXPIRY, Endpoint, Engine, Login, Origin, Point, Principal, Request, Role, Server, Software, Source, State, Trust,
    access_rules, expiry,
};
use crate::pools::{Pool, list_for_server};

// --- [VALUES] --------------------------------------------------------------------------

const ADVANCED: &str = "advanced_pg";

const RETENTION: SignedDuration = SignedDuration::from_hours(7 * 24);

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
    created_at: Option<Timestamp>,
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
        Some(Endpoint { host, port, role, private: Some(private), tls: self.ssl, database: self.database.clone().filter(|database| !database.is_empty()) })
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

    fn capabilities() -> Capabilities { Capabilities { administrator: AdministratorSource::Supplier, admits_nobody: false, .. } }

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
            engine: match cluster.engine.as_str() {
                ADVANCED => Engine::Postgres.into(),
                engine => [Engine::Postgres, Engine::Valkey].into_iter().find(|&known| slug(known) == engine).map_or_else(|| Software::Other(engine.to_owned()), Software::Known),
            },
            version: cluster.version,
            capacity: cluster.size.map(|size| Capacity { size, nodes: cluster.num_nodes, storage_bytes }),
            state: cluster.status.map(State::Native),
            role: Role::Primary,
            network: cluster.private_network_uuid.filter(|network| !network.is_empty()),
            sources,
            endpoints,
            administrator: cluster.connection.and_then(|connection| connection.user).filter(|user| !user.is_empty()),
            created_at: cluster.created_at,
            expires_at: cluster.tags.iter().flatten().filter_map(|tag| tag.split_once(':')).find(|(key, _)| *key == EXPIRY).and_then(|(_, at)| expiry(at.split(':').next()?)),
            ..
        };
        let (owner, location) = (marked(cluster.tags.iter().flatten()), Location { region: Some(cluster.region), zone: None });
        Ok(Observation { name: Some(cluster.name), location, ..Observation::new(&cluster.id, &cluster.id, owner, ready, observed) })
    }

    async fn create(team: &Team, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let Capacity { size, nodes, storage_bytes } = request.capacity;
        let (engine, version, firewall, restore) = match request.origin {
            Origin::Empty { administrator: Some(login), .. } => Err(Provider::Digitalocean.refuse(&login.user, Refusal::Unsupported("DigitalOcean issues the administrator"))),
            Origin::Empty { version, .. } => Ok((slug(request.engine).to_owned(), version.map(str::to_owned), request.sources.map(rules).transpose()?, None)),
            Origin::Restored { server, point } => {
                let servers: &dyn Supplier<Self> = team;
                let held = servers.read(Lookup::Id(server)).await?.ok_or_else(|| Provider::Digitalocean.refuse(server, Refusal::Absent))?;
                held.observed.runs(request.engine, None).ok_or_else(|| Provider::Digitalocean.refuse(server, Refusal::Unsupported("a restored cluster keeps its engine")))?;
                let name = held.name.ok_or_else(|| ProviderError::incomplete(Provider::Digitalocean, server))?;
                let sources = request.sources.or(held.observed.sources.as_ref()).ok_or_else(|| ProviderError::incomplete(Provider::Digitalocean, server))?;
                let edition = team.client.get::<Answer<Cluster>>(["databases", server], &[]).await?.item.engine;
                Ok((edition, held.observed.version, Some(rules(sources)?), Some(json!({ "database_name": name, "backup_created_at": point.timestamp_text() }))))
            }
        }?;
        let body = json!({
            "name": request.name,
            "engine": engine,
            "version": version,
            "size": size,
            "num_nodes": nodes.unwrap_or(NonZero::<u32>::MIN),
            "storage_size_mib": storage_bytes.map(|bytes| bytes.get().div_ceil(MIB)),
            "region": team.region()?,
            "private_network_uuid": request.network.map(|network| &network.id),
            "rules": firewall,
            "tags": iter::chain([owner_tag(owner)], request.expires_at.map(|at| expiry_tag(at, &owner.to_string()))).collect::<Vec<_>>(),
            "backup_restore": restore,
        });
        team.post(&["databases"], body).await
    }

    async fn apply(team: &Team, server: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (id, Change { capacity, sources, expires_at, managed_administrator }) = (&server.identity.id, change.missing(&server.observed));
        (!managed_administrator).ok_or_else(|| Provider::Digitalocean.refuse(id, Refusal::Unsupported("managed administrator credentials")))?;
        let firewall = sources.map(rules).transpose()?.map(|rules| ("firewall", json!({ "rules": rules })));
        let resize = capacity.map(|capacity| {
            let nodes = capacity.nodes.or_else(|| server.observed.capacity.as_ref()?.nodes);
            let grown = capacity.increased_storage(server.observed.capacity.as_ref()).map(|bytes| bytes.get().div_ceil(MIB));
            ("resize", omit_nulls(json!({ "size": capacity.size, "num_nodes": nodes, "storage_size_mib": grown })))
        });
        if let Some(at) = expires_at {
            let former = expiry_tags(team, id).await?;
            team.client.tag(&expiry_tag(at, id), "database", [id.as_str()]).await?;
            delete_tags(team, &former).await.map_err(ProviderError::unconfirmed)?;
        }
        let updates = stream::iter([firewall, resize].into_iter().flatten().enumerate()).map(Ok);
        let sending = updates.try_for_each(async |(index, (setting, body))| {
            let sent = team.client.submit(Method::PUT, ["databases", id, setting], Some(&body)).await;
            sent.map_err(|error| if index == 0 && expires_at.is_none() { error } else { error.unconfirmed() })
        });
        sending.await.map(|()| None)
    }

    async fn delete(team: &Team, server: &Observation<Self>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        delete_tags(team, &expiry_tags(team, &server.identity.id).await?).await?;
        team.erase(<Self as Kind<Team>>::ENDPOINT, server, request).await
    }
}

#[async_trait]
impl Access for Team {
    fn pools(&self) -> Option<&dyn Supplier<Pool>> { Some(self) }

    async fn list_pools(&self, server: &str) -> Result<Vec<Observation<Pool>>, ProviderError> { list_for_server(self, server).await }

    async fn login(&self, server: &Observation<Server>, endpoint: &Endpoint, principal: Principal<'_>) -> Result<Option<Login>, ProviderError> {
        let id = &server.identity.id;
        let Principal::Administrator = principal else { return Err(Provider::Digitalocean.refuse(id, Refusal::Unsupported("a cluster takes passwords alone"))) };
        let cluster = self.client.find::<Answer<Cluster>>(["databases", id]).await?.ok_or_else(|| Provider::Digitalocean.refuse(id, Refusal::Absent))?.item;
        let selected = if endpoint.private == Some(true) { cluster.private_connection } else { cluster.connection };
        let Credentials { user, password, .. } = selected.ok_or_else(|| Provider::Digitalocean.refuse(id, Refusal::State("the selected connection is not available")))?;
        Ok(user.zip(password).map(|(user, password)| Login { user, password }))
    }

    async fn trust(&self, server: &Observation<Server>) -> Result<Trust, ProviderError> {
        const DECODE: &str = "decode the authority of the cluster";
        let id = &server.identity.id;
        match self.client.get::<Answer<Cluster>>(["databases", id], &[]).await?.item.engine.as_str() {
            ADVANCED => Ok(Trust::PublicRoots),
            engine if engine == slug(Engine::Valkey) => Ok(Trust::Unknown),
            _ => {
                let Certificate { certificate } = self.client.get::<Answer<_>>(["databases", id, "ca"], &[]).await?.item;
                let certificate = base64::Engine::decode(&BASE64_STANDARD, certificate).map_err(ProviderError::sdk(Provider::Digitalocean, DECODE))?;
                String::from_utf8(certificate).map(Trust::Authority).map_err(ProviderError::sdk(Provider::Digitalocean, DECODE))
            }
        }
    }

    async fn window(&self, server: &Observation<Server>) -> Result<RangeInclusive<Timestamp>, ProviderError> {
        let now = Timestamp::now();
        let retained = now - RETENTION;
        Ok(server.observed.created_at.map_or(retained, |created| created.max(retained))..=now)
    }

    async fn reset_administrator(&self, server: &Observation<Server>, login: &Login, _: Uuid, _: Duration) -> Result<(), ProviderError> {
        self.client.submit(Method::POST, ["databases", &server.identity.id, "users", &login.user, "reset_auth"], Some(&json!({}))).await
    }

    async fn latest(&self, server: &Observation<Server>) -> Result<(Point, Timestamp), ProviderError> {
        let newest = self.backups(&server.identity.id).await?.into_iter().filter_map(|backup| backup.created_at).max();
        let earliest = newest.or(server.observed.created_at).ok_or_else(|| ProviderError::incomplete(Provider::Digitalocean, &server.identity.id))?;
        Ok((Point::Latest, earliest))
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

fn expiry_tag(at: Timestamp, server: &str) -> String { format!("{EXPIRY}:{}:{server}", at.as_second()) }

async fn expiry_tags(team: &Team, id: &str) -> Result<Vec<String>, ProviderError> {
    let cluster = team.client.find::<Answer<Cluster>>(["databases", id]).await?;
    let tags = cluster.into_iter().filter_map(|answer| answer.item.tags).flatten();
    Ok(tags.filter(|tag| tag.split_once(':').is_some_and(|(key, _)| key == EXPIRY)).collect())
}

async fn delete_tags(team: &Team, tags: &[String]) -> Result<(), ProviderError> { join_all(tags.iter().map(|tag| team.client.delete(["tags", tag]))).await.into_iter().collect() }

fn rules(sources: &BTreeSet<Source>) -> Result<Value, ProviderError> {
    let rule = |source: &Source| {
        let (kind, value) = match source {
            Source::Network(IpNet::V4(network)) if network.prefix_len() == network.max_prefix_len() => ("ip_addr", network.addr().to_string()),
            Source::Network(IpNet::V4(network)) => ("ip_addr", network.to_string()),
            Source::Machine(id) => ("droplet", id.clone()),
            Source::Tag(tag) => ("tag", tag.clone()),
            Source::Other(rule) => rule.split_once(':').map(|(kind, value)| (kind, value.to_owned()))?,
            Source::Network(IpNet::V6(_)) | Source::SecurityGroup(_) => return None,
        };
        Some(json!({ "type": kind, "value": value }))
    };
    let refuse = |subject: &str, reason| Provider::Digitalocean.refuse(subject, Refusal::Unsupported(reason));
    match (sources.len(), sources.contains(&Source::EVERYONE)) {
        (0, _) => Err(refuse("an empty set of sources", "a cluster without rules is open to every address")),
        (1, true) => Ok(json!([])),
        (_, true) => Err(refuse("every address beside other sources", "a cluster that is open to every address has no other rule")),
        (_, false) => access_rules(sources, Provider::Digitalocean, "DigitalOcean admits IPv4 networks, Droplets, tags, Kubernetes clusters and apps", rule),
    }
}

pub(crate) const fn slug(engine: Engine) -> &'static str {
    match engine {
        Engine::Postgres => "pg",
        Engine::Valkey => "valkey",
    }
}
