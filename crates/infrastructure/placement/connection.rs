use core::borrow::Borrow;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::BTreeMap;

use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use url::{Host, Url};
use validated::Validated;
use zirbana::app::App;
use zirbana::errors::Subject;
use zirbana::hosting::{HostedService, ServiceKind};
use zirbana::names::{Key, Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::{Owner, ProcessReference};
use zirbana::resource::Request;
use zirbana::resource::connection::{Property, properties};
use zirbana::resource::queue::Role;

use crate::PlanError;
use crate::catalog::{REGION, Routing, ServiceEngine, interface, ports};
use crate::errors::service;
use crate::postgres::{EngineRole, POOLER, engine_role};
use crate::services::{DeliveryMode, Instance, ServicePlacement, Share, requested_owner, resource_name};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Connection<'share> {
    Database { native_name: &'share str, password: &'share SecretString, reader: &'share SecretString },
    Prefix { native_name: &'share str, password: &'share SecretString },
    Bucket { native_name: &'share str, id: &'share SecretString, secret: &'share SecretString },
    Queue { name: &'share Owner, role: &'share Owner, database: &'share Owner, password: &'share SecretString },
    Stream { native_name: &'share str, app: &'share Name, password: &'share SecretString },
    Identity(IdentityEndpoint<'share>),
}

#[derive(Debug, Clone, Copy)]
pub enum Credential<'kept> {
    Password(&'kept SecretString),
    Key { id: &'kept SecretString, secret: &'kept SecretString },
    Identity(IdentityEndpoint<'kept>),
}

#[derive(Debug, Clone, Copy)]
pub enum Access<'network> {
    Loopback,
    Bridge { proxy: Option<&'network Name> },
    Private { proxy: Option<&'network Name>, hosts: &'network BTreeMap<Name, IpAddr> },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tls {
    #[default]
    Disabled,
    Require,
    VerifyFull,
}

impl Tls {
    const fn postgres(self) -> &'static str {
        match self {
            Self::Disabled => "disable",
            Self::Require => "require",
            Self::VerifyFull => "verify-full",
        }
    }
}

#[derive(Debug, Clone)]
pub struct HostedEndpoint {
    pub host: Host<String>,
    pub port: NonZero<u16>,
    pub pool: Option<PostgresPool>,
    pub reader: Option<(Host<String>, NonZero<u16>)>,
    pub region: Option<String>,
    pub tls: Tls,
}

#[derive(Debug, Clone)]
pub enum PostgresPool {
    Shared { host: Host<String>, port: NonZero<u16> },
    Named(BTreeMap<String, BTreeMap<String, NamedPool>>),
}

#[derive(Debug, Clone)]
pub struct NamedPool {
    pub host: Host<String>,
    pub port: NonZero<u16>,
    pub database: String,
}

impl PostgresPool {
    fn endpoint<'pool>(&'pool self, database: &'pool str, user: &str) -> Option<(&'pool Host<String>, NonZero<u16>, &'pool str)> {
        match self {
            Self::Shared { host, port } => Some((host, *port, database)),
            Self::Named(databases) => databases.get(database)?.get(user).map(|pool| (&pool.host, pool.port, pool.database.as_str())),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct IdentityEndpoint<'endpoint> {
    pub issuer: &'endpoint Url,
    pub discovery: &'endpoint Url,
    pub jwks: &'endpoint Url,
    pub audience: &'endpoint str,
    pub client: Option<SignIn<'endpoint>>,
}

#[derive(Debug, Clone, Copy)]
pub struct SignIn<'endpoint> {
    pub id: &'endpoint str,
    pub secret: Option<&'endpoint SecretString>,
    pub callback: &'endpoint Url,
    pub scopes: Option<&'endpoint str>,
}

#[derive(Debug, Clone, Copy)]
pub enum ServiceEndpoint<'kept> {
    Machine(&'kept BTreeMap<NonZero<u16>, NonZero<u16>>),
    Hosted(&'kept HostedEndpoint),
    Identity,
}

#[derive(Debug, Clone)]
pub struct Serving<'kept> {
    pub endpoint: ServiceEndpoint<'kept>,
    pub credentials: BTreeMap<&'kept str, Credential<'kept>>,
}

#[derive(Debug)]
pub enum Binding<'definition, P> {
    Service(ServiceBinding<'definition, P>),
    Process(&'definition ProcessReference),
}

#[derive(Debug)]
pub struct ServiceBinding<'instance, P> {
    pub instance: &'instance Instance<P>,
    pub share: &'instance Share,
    queue: Option<QueueBinding>,
}

impl<'instance, P> ServiceBinding<'instance, P> {
    #[must_use]
    pub fn credential_name(&self) -> Cow<'instance, str> {
        self.queue.as_ref().map_or(Cow::Borrowed(self.share.native_name.as_str()), |queue| Cow::Owned(resource_name(&queue.role, ServiceKind::RelationalDatabase)))
    }

    fn connection<'held>(&'held self, app: &'held App, request: &Request, credentials: &BTreeMap<&str, Credential<'held>>) -> Result<Connection<'held>, PlanError> {
        let (login, native_name) = (self.credential_name(), self.share.native_name.as_str());
        let absent = |role: &str| PlanError::unconnected(service(self.instance.name()), format!("holds no credential for `{role}`"));
        let password = |role: &str| match credentials.get(role) {
            Some(Credential::Password(password)) => Ok(*password),
            _ => Err(absent(role)),
        };
        match (request, &self.queue, credentials.get(login.as_ref())) {
            (Request::Postgres(_), ..) => Ok(Connection::Database { native_name, password: password(&login)?, reader: password(&engine_role(native_name, EngineRole::Reader))? }),
            (Request::Cache | Request::Kv, ..) => Ok(Connection::Prefix { native_name, password: password(&login)? }),
            (Request::Stream(_), ..) => Ok(Connection::Stream { native_name, app: app.id.name(), password: password(&login)? }),
            (_, Some(QueueBinding { name, role, database }), _) => Ok(Connection::Queue { name, role, database, password: password(&login)? }),
            (Request::Bucket(_), _, Some(Credential::Key { id, secret })) => Ok(Connection::Bucket { native_name, id, secret }),
            (Request::Identity(_), _, Some(Credential::Identity(endpoint))) => Ok(Connection::Identity(*endpoint)),
            _ => Err(absent(&login)),
        }
    }
}

#[derive(Debug)]
struct QueueBinding {
    name: Owner,
    database: Owner,
    role: Owner,
}

#[derive(Debug)]
pub struct Bindings<'definition, P> {
    holders: BTreeMap<&'definition Owner, (&'definition Instance<P>, &'definition Share)>,
    homes: BTreeMap<&'definition Owner, (&'definition Instance<P>, &'definition Share)>,
}

impl<'definition, P> Bindings<'definition, P> {
    #[must_use]
    pub fn new<I: Borrow<Instance<P>>>(instances: &'definition [I]) -> Self {
        let shares = instances.iter().map(Borrow::borrow).flat_map(|instance| instance.shares.iter().map(move |share| (instance, share)));
        let stored = shares.clone().flat_map(|held @ (_, share)| {
            let stored = share.kind.messages().filter(|message| matches!(message.delivery, DeliveryMode::Stored { .. }));
            stored.map(move |message| (&message.name, held))
        });
        let homes = stored.collect();
        Self { holders: shares.map(|held @ (_, share)| (&share.owner, held)).collect(), homes }
    }

    #[must_use]
    pub fn work_database(&self, owner: &Owner) -> Option<(&'definition Instance<P>, &'definition Share)> { self.homes.get(owner).copied() }

    #[must_use]
    pub fn transfer_counts(&self) -> BTreeMap<&'definition Owner, usize> {
        let transfers = self.holders.values().flat_map(|(_, share)| {
            let forwarded = share.kind.messages().filter(|message| matches!(message.delivery, DeliveryMode::Forwarded(_)));
            forwarded.filter_map(|message| Some((&share.owner, &self.homes.get(&message.name)?.1.owner)))
        });
        let ends = transfers.sorted_unstable().dedup().flat_map(<[_; 2]>::from);
        ends.sorted_unstable().dedup_with_count().map(|(count, owner)| (owner, count)).collect()
    }

    pub fn resolve(
        &self,
        app: &'definition App,
    ) -> impl ExactSizeIterator<Item = (&'definition Key, zirbana::resource::connection::Connection<'definition>, Result<Binding<'definition, P>, PlanError>)> {
        app.connections().map(move |(key, need)| {
            let binding = self.bind(app, key, need.request);
            (key, need, binding)
        })
    }

    pub fn get(&self, app: &'definition App, key: &Key) -> Result<Option<Binding<'definition, P>>, PlanError> { app.resources.get(key).map(|request| self.bind(app, key, request)).transpose() }

    fn bind(&self, app: &App, key: &Key, request: &'definition Request) -> Result<Binding<'definition, P>, PlanError> {
        let owner = requested_owner(app, key, request);
        let (holder, queue) = match (request, request.queue_role()) {
            (Request::Process(reference), _) => return Ok(Binding::Process(reference)),
            (_, None) => (owner, None),
            (_, Some(role)) => {
                let (_, home) = self.work_database(&owner).ok_or_else(|| PlanError::unconnected(Subject::Owner(owner.clone()), "has no home database in this plan"))?;
                let own = |held: &Key| Owner::App { app: app.id.clone(), key: held.clone() };
                let outbox = (role == Role::Sender).then(|| app.publishing_database(key)).transpose().map_err(|refused| PlanError::Refused(NEVec::new(refused)))?.flatten();
                let (database, login) = match (role, outbox) {
                    (Role::Sender, Some(outbox)) => (own(outbox), own(outbox)),
                    (Role::Sender, None) => (home.owner.clone(), own(key)),
                    (Role::Private | Role::Receiver, _) => (home.owner.clone(), home.owner.clone()),
                };
                (database.clone(), Some(QueueBinding { name: owner, database, role: login }))
            }
        };
        let &(instance, share) = self.holders.get(&holder).ok_or(PlanError::Unbound { owner: holder })?;
        Ok(Binding::Service(ServiceBinding { instance, share, queue }))
    }
}

impl<P: ServicePlacement> Bindings<'_, P> {
    pub fn connect(
        &self,
        document: &Document,
        app: &App,
        kept: &BTreeMap<Name, Serving<'_>>,
        access: Access<'_>,
        processes: &BTreeMap<ProcessReference, SocketAddr>,
    ) -> Result<Vec<(VariableName, SecretString)>, NEVec<PlanError>> {
        let connections = app.connections().map(|(key, need)| {
            let variables = need.fields.into_iter().map(|field| (field.property, field.variable));
            match self.bind(app, key, need.request)? {
                Binding::Process(reference) => process_values(document, reference, access, processes, variables),
                Binding::Service(service) => {
                    let name = service.instance.name();
                    let served = kept.get(name).ok_or_else(|| PlanError::unrecorded(name))?;
                    let connection = service.connection(app, need.request, &served.credentials)?;
                    addressed(connection, need.kind, name, &service.instance.placed, served.endpoint, access, variables)
                }
            }
        });
        connections.collect::<Validated<Vec<_>, _>>().map(|values| values.into_iter().flatten().collect()).ok()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn outputs(
    connection: Connection<'_>,
    category: ServiceKind,
    instance: &Name,
    engine: ServiceEngine,
    loopback: &BTreeMap<NonZero<u16>, NonZero<u16>>,
) -> Result<Vec<(Property, SecretString)>, PlanError> {
    addressed(connection, category, instance, &engine, ServiceEndpoint::Machine(loopback), Access::Loopback, properties(category).iter().map(|&property| (property, property)))
}

fn addressed<K>(
    connection: Connection<'_>,
    category: ServiceKind,
    instance: &Name,
    offering: &impl ServicePlacement,
    target: ServiceEndpoint<'_>,
    access: Access<'_>,
    properties: impl IntoIterator<Item = (Property, K)>,
) -> Result<Vec<(K, SecretString)>, PlanError> {
    let engine = offering.engine();
    let malformed = |reason: String| PlanError::unconnected(service(instance), reason);
    let absent = |property| PlanError::unconnected(service(instance), format!("supplies no {property} value for {category}"));
    let reached = match connection {
        Connection::Identity(_) => None,
        _ => Some(endpoint(category, instance, engine, target, access)?),
    };
    let tls = match (connection, &reached) {
        (Connection::Identity(identity), _) => identity.issuer.scheme() == "https",
        (_, reached) => reached.as_ref().is_some_and(|endpoint| endpoint.tls != Tls::Disabled),
    };
    let value = |property| {
        let endpoint = || reached.as_ref().ok_or_else(|| absent(property));
        let postgres = |user: &str, password: &SecretString, database: &str| {
            let endpoint = endpoint()?;
            let (host, port, database) = match (property, &endpoint.pool, &endpoint.reader) {
                (Property::PoolUrl, pool, _) => pool.as_ref().and_then(|pool| pool.endpoint(database, user)).ok_or_else(|| absent(property))?,
                (Property::ReadUrl, _, Some((host, port))) => (host, *port, database),
                _ => (&endpoint.host, endpoint.port, database),
            };
            located("postgresql", host, port, (user, password), database, [("sslmode", endpoint.tls.postgres())]).map_err(malformed)
        };
        let text = match (connection, property) {
            (_, Property::Tls) => tls.to_string(),
            (Connection::Database { password, .. } | Connection::Prefix { password, .. }, Property::Password) => return Ok(password.clone()),
            (Connection::Bucket { secret, .. }, Property::SecretAccessKey)
            | (Connection::Identity(IdentityEndpoint { client: Some(SignIn { secret: Some(secret), .. }), .. }), Property::ClientSecret) => return Ok(secret.clone()),
            (Connection::Bucket { id, .. }, Property::AccessKeyId) => return Ok(id.clone()),
            (Connection::Database { native_name, password, .. } | Connection::Stream { native_name, password, .. }, Property::Url | Property::PoolUrl) =>
                return postgres(native_name, password, native_name),
            (Connection::Database { native_name, reader, .. }, Property::ReadUrl) => return postgres(&engine_role(native_name, EngineRole::Reader), reader, native_name),
            (Connection::Queue { role, database, password, .. }, Property::Url | Property::PoolUrl) =>
                return postgres(&resource_name(role, ServiceKind::RelationalDatabase), password, &resource_name(database, ServiceKind::RelationalDatabase)),
            (Connection::Prefix { native_name, password }, Property::Url) =>
                return located(if tls { "rediss" } else { "redis" }, &endpoint()?.host, endpoint()?.port, (native_name, password), "", []).map_err(malformed),
            (Connection::Database { .. } | Connection::Prefix { .. }, Property::Host) => host_name(&endpoint()?.host),
            (Connection::Database { .. } | Connection::Prefix { .. }, Property::Port) => endpoint()?.port.to_string(),
            (Connection::Database { native_name, .. }, Property::User | Property::Database)
            | (Connection::Prefix { native_name, .. }, Property::User)
            | (Connection::Bucket { native_name, .. }, Property::Bucket)
            | (Connection::Stream { native_name, .. }, Property::Name) => native_name.to_owned(),
            (Connection::Prefix { native_name, .. }, Property::Prefix) => format!("{native_name}:"),
            (Connection::Bucket { .. }, Property::Endpoint) => {
                let url = Url::parse(&format!("{}://{}:{}", if tls { "https" } else { "http" }, endpoint()?.host, endpoint()?.port));
                url.map_err(|source| malformed(source.to_string()))?.origin().ascii_serialization()
            }
            (Connection::Bucket { .. }, Property::Region) => endpoint()?.region.clone().ok_or_else(|| absent(property))?,
            (Connection::Bucket { .. }, Property::ForcePathStyle) => (!matches!(offering.provider(), Some(HostedService::AwsObjectStorage(_) | HostedService::DigitaloceanSpaces(_)))).to_string(),
            (Connection::Bucket { .. }, Property::RequestChecksumCalculation) =>
                if matches!(offering.provider(), Some(HostedService::AwsObjectStorage(_))) { "WHEN_SUPPORTED" } else { "WHEN_REQUIRED" }.to_owned(),
            (Connection::Queue { .. } | Connection::Stream { .. }, Property::Store) => {
                let default = || interface(category).instance.map(|(_, default)| default);
                engine.or_else(default).ok_or_else(|| absent(property))?.to_string()
            }
            (Connection::Queue { name, .. }, Property::Name) => resource_name(name, ServiceKind::Queue),
            (Connection::Stream { app, .. }, Property::App) => app.to_string(),
            (Connection::Identity(identity), Property::Issuer) => identity.issuer.to_string(),
            (Connection::Identity(identity), Property::DiscoveryUrl) => identity.discovery.to_string(),
            (Connection::Identity(identity), Property::JwksUrl) => identity.jwks.to_string(),
            (Connection::Identity(identity), Property::Audience) => identity.audience.to_owned(),
            (Connection::Identity(IdentityEndpoint { client: Some(client), .. }), Property::ClientId) => client.id.to_owned(),
            (Connection::Identity(IdentityEndpoint { client: Some(client), .. }), Property::Callback) => client.callback.to_string(),
            (Connection::Identity(IdentityEndpoint { client: Some(SignIn { scopes: Some(scopes), .. }), .. }), Property::Scopes) => (*scopes).to_owned(),
            _ => return Err(absent(property)),
        };
        Ok(SecretString::from(text))
    };
    properties.into_iter().map(|(property, key)| value(property).map(|value| (key, value))).collect()
}

fn process_values(
    document: &Document,
    reference: &ProcessReference,
    access: Access<'_>,
    processes: &BTreeMap<ProcessReference, SocketAddr>,
    variables: impl Iterator<Item = (Property, VariableName)>,
) -> Result<Vec<(VariableName, SecretString)>, PlanError> {
    let absent = |reason: &str| PlanError::unconnected(Subject::Process(reference.clone()), reason);
    let (host, port) = match processes.get(reference) {
        Some(address) => (ip_host(address.ip()), NonZero::new(address.port())),
        None => {
            let app = document.apps.iter().find(|declared| declared.id == reference.app);
            let (app, process) = app.and_then(|app| Some((app, app.process(&reference.process)?))).ok_or_else(|| absent("has no reachable endpoint"))?;
            let host = match access {
                Access::Loopback => Host::Ipv4(Ipv4Addr::LOCALHOST),
                Access::Bridge { .. } | Access::Private { .. } => Host::Domain(reference.hostname().to_string()),
            };
            (host, app.serving_port(process))
        }
    };
    let port = port.ok_or_else(|| absent("has no serving port"))?;
    let endpoint = Url::parse(&format!("http://{host}:{port}")).map_err(|source| absent(&source.to_string()))?;
    let values = variables.filter_map(|(property, variable)| {
        let value = match property {
            Property::Host => host_name(&host),
            Property::Port => port.to_string(),
            Property::Url => endpoint.as_str().to_owned(),
            _ => return None,
        };
        Some((variable, SecretString::from(value)))
    });
    Ok(values.collect())
}

fn host_name(host: &Host<String>) -> String {
    match host {
        Host::Domain(domain) => domain.clone(),
        Host::Ipv4(address) => address.to_string(),
        Host::Ipv6(address) => address.to_string(),
    }
}

const fn ip_host(address: IpAddr) -> Host<String> {
    match address {
        IpAddr::V4(address) => Host::Ipv4(address),
        IpAddr::V6(address) => Host::Ipv6(address),
    }
}

fn endpoint<'target>(category: ServiceKind, instance: &Name, engine: Option<ServiceEngine>, target: ServiceEndpoint<'target>, access: Access<'_>) -> Result<Cow<'target, HostedEndpoint>, PlanError> {
    let refused = |reason: String| PlanError::unconnected(service(instance), reason);
    let (published, engine) = match (target, engine) {
        (ServiceEndpoint::Hosted(endpoint), _) => return Ok(Cow::Borrowed(endpoint)),
        (ServiceEndpoint::Machine(published), Some(engine)) => (published, engine),
        (ServiceEndpoint::Machine(_) | ServiceEndpoint::Identity, _) => return Err(refused(format!("gives no connection value for {category}"))),
    };
    let (proxy, remote) = match access {
        Access::Private { proxy, hosts } => (proxy, hosts.get(instance).copied().map(ip_host)),
        Access::Bridge { proxy } => (proxy, None),
        Access::Loopback => (None, Some(Host::Ipv4(Ipv4Addr::LOCALHOST))),
    };
    let bridge = remote.is_none() && interface(category).routing == Routing::Direct;
    let host = match (remote, proxy) {
        (Some(host), _) => host,
        (None, _) if bridge => Host::Domain(instance.to_string()),
        (None, Some(proxy)) => Host::Domain(proxy.to_string()),
        (None, None) => return Err(refused("requires a proxy on this network".to_owned())),
    };
    let reached = ports(engine).iter().map(|port| if bridge { Ok(*port) } else { published.get(port).copied().ok_or(*port) });
    let (reached, missing): (Vec<_>, Vec<_>) = reached.partition_result();
    match (reached.as_slice(), missing.as_slice()) {
        ([port, poolers @ ..], []) => {
            let pooler = if bridge { Host::Domain(format!("{instance}-{POOLER}")) } else { host.clone() };
            let pool = poolers.first().map(|&listening| PostgresPool::Shared { host: pooler, port: listening });
            let region = (engine == ServiceEngine::Seaweedfs).then(|| REGION.to_owned());
            Ok(Cow::Owned(HostedEndpoint { host, port: *port, pool, reader: None, region, tls: Tls::Disabled }))
        }
        ([], []) => Err(refused(format!("gives no connection value for {category}"))),
        (_, missing) => Err(PlanError::unpublished(instance, missing)),
    }
}

fn located<'query>(
    scheme: &str,
    host: &Host<String>,
    port: NonZero<u16>,
    (user, password): (&str, &SecretString),
    path: &str,
    query: impl IntoIterator<Item = (&'query str, &'query str)>,
) -> Result<SecretString, String> {
    let mut url = Url::parse(&format!("{scheme}://{host}:{port}")).map_err(|source| source.to_string())?;
    let refused = |()| format!("is at {scheme}://{host}:{port}, which holds no login or path");
    if !path.is_empty() {
        url.path_segments_mut().map_err(refused)?.push(path);
    }
    url.set_username(user).map_err(refused)?;
    url.set_password(Some(password.expose_secret())).map_err(refused)?;
    query.into_iter().for_each(|(key, value)| {
        url.query_pairs_mut().append_pair(key, value);
    });
    Ok(SecretString::from(String::from(url)))
}
