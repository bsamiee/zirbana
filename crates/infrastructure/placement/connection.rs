use core::borrow::Borrow;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use petgraph::graphmap::DiGraphMap;
use petgraph::visit::{Dfs, Visitable, Walker};
use secrecy::{ExposeSecret, SecretString};
use url::{Host, Url};
use zirbana::app::App;
use zirbana::errors::Subject;
use zirbana::hosting::{HostedService, ServiceKind};
use zirbana::names::{Key, Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::{Owner, ProcessReference};
use zirbana::resource::connection::{Property, properties};
use zirbana::resource::queue::Role;
use zirbana::resource::{Request, shared};

use crate::PlanError;
use crate::catalog::{REGION, Routing, ServiceEngine, interface, ports};
use crate::errors::service;
use crate::postgres::{EngineRole, POOLER, POOLER_PORT, PORT, engine_role};
use crate::services::{DeliveryMode, Instance, MessageBinding, ServicePlacement, Share, resource_name};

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
}

#[derive(Debug)]
struct QueueBinding {
    name: Owner,
    database: Owner,
    role: Owner,
}

#[derive(Debug)]
pub struct Bindings<'definition, P> {
    instances: Vec<&'definition Instance<P>>,
    holders: BTreeMap<&'definition Owner, (&'definition Instance<P>, &'definition Share)>,
    homes: BTreeMap<&'definition Owner, (&'definition Instance<P>, &'definition Share)>,
}

impl<'definition, P> Bindings<'definition, P> {
    #[must_use]
    pub fn new<I: Borrow<Instance<P>>>(instances: &'definition [I]) -> Self {
        let instances = instances.iter().map(Borrow::borrow).collect::<Vec<_>>();
        let shares = instances.iter().copied().flat_map(|instance| instance.shares.iter().map(move |share| (instance, share)));
        let holders = shares.clone().map(|(instance, share)| (&share.owner, (instance, share))).collect::<BTreeMap<_, _>>();
        let homes = shares
            .flat_map(|(instance, share)| share.kind.messages().filter_map(move |work| matches!(work.delivery, DeliveryMode::Stored { .. }).then_some((&work.name, (instance, share)))))
            .collect();

        Self { instances, holders, homes }
    }

    #[must_use]
    pub fn work_database(&self, owner: &Owner) -> Option<(&'definition Instance<P>, &'definition Share)> { self.homes.get(owner).copied() }

    #[must_use]
    pub fn transfer_counts(&self) -> BTreeMap<&'definition Owner, usize> {
        self.transfers()
            .map(|(_, source, _, _, destination)| [&source.owner, &destination.owner])
            .sorted_unstable()
            .dedup()
            .flatten()
            .sorted_unstable()
            .dedup_with_count()
            .map(|(count, owner)| (owner, count))
            .collect()
    }

    pub(crate) fn transfers(&self) -> impl Iterator<Item = (&'definition Instance<P>, &'definition Share, &'definition MessageBinding, &'definition Instance<P>, &'definition Share)> {
        self.holders.values().flat_map(move |&(instance, share)| {
            share.kind.messages().filter_map(move |work| {
                let &(target, home) = self.homes.get(&work.name)?;
                matches!(work.delivery, DeliveryMode::Forwarded(_)).then_some((instance, share, work, target, home))
            })
        })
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

    pub(crate) fn bind(&self, app: &App, key: &Key, request: &'definition Request) -> Result<Binding<'definition, P>, PlanError> {
        let Self { holders, .. } = self;
        let owner = Owner::App { app: app.id.clone(), key: key.clone() };
        let named = shared(request).map_or_else(|| owner.clone(), |name| Owner::Backend { name: name.clone() });
        let service = || {
            let sends = request.queue_role() == Some(Role::Sender);
            let queue = match request {
                Request::Queue(_) | Request::Receive(_) => {
                    let sender = sends
                        .then(|| app.publishing_database(key))
                        .transpose()
                        .map_err(|refused| PlanError::Refused(NEVec::new(refused)))?
                        .flatten()
                        .map(|key| Owner::App { app: app.id.clone(), key: key.clone() });
                    let (database, role) = match (sends, sender.as_ref(), self.work_database(&named).map(|(_, share)| &share.owner)) {
                        (true, Some(database), Some(_)) => Ok((database, database)),
                        (true, None, Some(home)) => Ok((home, &owner)),
                        (false, _, Some(home)) => Ok((home, home)),
                        (_, _, None) => Err(PlanError::unconnected(Subject::Owner(named.clone()), "has no home database in this plan")),
                    }?;
                    Some(QueueBinding { name: named.clone(), database: database.clone(), role: role.clone() })
                }
                _ => None,
            };
            let holder = match (request, &queue) {
                (_, Some(queue)) => &queue.database,
                (Request::Bucket(_), None) => &named,
                (_, None) => &owner,
            };
            let &(instance, share) = holders.get(holder).ok_or_else(|| PlanError::Unbound { owner: holder.clone() })?;
            Ok(Binding::Service(ServiceBinding { instance, share, queue }))
        };
        match request {
            Request::Process(reference) => Ok(Binding::Process(reference)),
            _ => service(),
        }
    }
}

impl<'definition, P: ServicePlacement> Bindings<'definition, P> {
    #[must_use]
    pub fn needed(&self, app: &App) -> Vec<&'definition Instance<P>> {
        let origins = app.resources.iter().filter_map(|(key, request)| match self.bind(app, key, request) {
            Ok(Binding::Service(binding)) => Some(binding.instance.name()),
            Ok(Binding::Process(_)) | Err(_) => None,
        });
        let transfers = self.transfers().map(|(source, _, _, destination, _)| (source.name(), destination.name()));
        let graph = DiGraphMap::<_, ()>::from_edges(transfers);
        let reachable = Dfs::from_parts(origins.collect(), graph.visit_map()).iter(&graph).collect::<BTreeSet<_>>();
        let proxied = self.instances.iter().copied().filter(|instance| reachable.contains(instance.name()) && matches!(interface(instance.category).routing, Routing::Proxied));
        self.instances
            .iter()
            .copied()
            .filter(|instance| reachable.contains(instance.name()) || instance.category == ServiceKind::ReverseProxy && proxied.clone().any(|service| service.placed.shares_host(&instance.placed)))
            .collect()
    }

    pub fn connect(
        &self,
        document: &Document,
        app: &'definition App,
        kept: &BTreeMap<Name, Serving<'_>>,
        access: Access<'_>,
        processes: &BTreeMap<ProcessReference, SocketAddr>,
    ) -> Result<Vec<(VariableName, SecretString)>, NEVec<PlanError>> {
        let outcomes = self.resolve(app).map(|(_, need, binding)| {
            let category = need.kind;
            let variables = need.fields.into_iter().map(|field| (field.property, field.variable));
            let binding = match binding? {
                Binding::Service(service) => service,
                Binding::Process(reference) => {
                    let absent = |reason: &str| PlanError::unconnected(Subject::Process(reference.clone()), reason);
                    let (host, port) = match processes.get(reference) {
                        Some(address) => (ip_host(address.ip()), NonZero::new(address.port()).ok_or_else(|| absent("has no serving port"))?),
                        None => {
                            let target = document
                                .apps
                                .iter()
                                .find(|declared| declared.id == reference.app)
                                .and_then(|declared| Some((declared, declared.process(&reference.process)?)))
                                .ok_or_else(|| absent("has no reachable endpoint"))?;
                            let host = match access {
                                Access::Loopback => Host::Ipv4(Ipv4Addr::LOCALHOST),
                                Access::Bridge { .. } | Access::Private { .. } => Host::Domain(reference.hostname().to_string()),
                            };
                            (host, target.0.serving_port(target.1).ok_or_else(|| absent("has no serving port"))?)
                        }
                    };
                    let endpoint = Url::parse(&format!("http://{host}:{port}")).map_err(|source| absent(&source.to_string()))?;
                    let host = host_name(&host);
                    let values = variables.into_iter().filter_map(|(property, variable)| {
                        let value = match property {
                            Property::Host => host.clone(),
                            Property::Port => port.to_string(),
                            Property::Url => endpoint.as_str().to_owned(),
                            _ => return None,
                        };
                        Some((variable, SecretString::from(value)))
                    });
                    return Ok(values.collect());
                }
            };
            let selected = binding.instance;
            let native_name = binding.share.native_name.as_str();
            let credential = binding.credential_name();
            let instance = selected.name();
            let served = kept.get(instance).ok_or_else(|| PlanError::unrecorded(instance))?;
            let unlogged = |login: &str| PlanError::unconnected(service(instance), format!("holds no credential for `{login}`"));
            let password = |login: &str| match served.credentials.get(login) {
                Some(Credential::Password(password)) => Ok(*password),
                Some(Credential::Key { .. } | Credential::Identity(_)) | None => Err(unlogged(login)),
            };
            let connection = match need.request {
                Request::Postgres(_) => Ok(Connection::Database { native_name, password: password(&credential)?, reader: password(&engine_role(native_name, EngineRole::Reader))? }),
                Request::Cache | Request::Kv => Ok(Connection::Prefix { native_name, password: password(&credential)? }),
                Request::Bucket(_) => match served.credentials.get(credential.as_ref()) {
                    Some(Credential::Key { id, secret }) => Ok(Connection::Bucket { native_name, id, secret }),
                    Some(Credential::Password(_) | Credential::Identity(_)) | None => Err(unlogged(native_name)),
                },
                Request::Stream(_) => Ok(Connection::Stream { native_name, app: app.id.name(), password: password(&credential)? }),
                Request::Queue(_) | Request::Receive(_) => binding.queue.as_ref().map_or_else(
                    || Err(PlanError::unconnected(service(instance), format!("gives no connection value for {category}"))),
                    |QueueBinding { name, role, database }| Ok(Connection::Queue { name, role, database, password: password(&credential)? }),
                ),
                Request::Identity(_) => match served.credentials.get(credential.as_ref()) {
                    Some(Credential::Identity(endpoint)) => Ok(Connection::Identity(*endpoint)),
                    Some(Credential::Key { .. } | Credential::Password(_)) | None => Err(unlogged(native_name)),
                },
                Request::Process(_) => Err(PlanError::unconnected(service(instance), format!("gives no connection value for {category}"))),
            }?;
            addressed(connection, category, instance, &selected.placed, served.endpoint, access, variables)
        });
        let (values, failed): (Vec<_>, Vec<_>) = outcomes.partition_result();
        NEVec::try_from_vec(failed).map_or_else(|| Ok(values.into_iter().flatten().collect()), Err)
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
    let endpoint = match connection {
        Connection::Identity(_) => None,
        _ => Some(endpoint(category, instance, engine, target, access)?),
    };
    let value = |property| {
        let tls = || endpoint.as_ref().is_some_and(|endpoint| endpoint.tls != Tls::Disabled);
        let endpoint = || endpoint.as_ref().ok_or_else(|| absent(property));
        let hostname = || endpoint().map(|endpoint| &endpoint.host);
        let pg = |user: &str, password: &SecretString, database: &str| {
            let endpoint = endpoint()?;
            let direct = (&endpoint.host, endpoint.port, database);
            let pooled = || endpoint.pool.as_ref().and_then(|pool| pool.endpoint(database, user));
            let (host, port, database) = match property {
                Property::PoolUrl => pooled().ok_or_else(|| absent(property))?,
                Property::ReadUrl => endpoint.reader.as_ref().map_or(direct, |(host, port)| (host, *port, database)),
                _ => direct,
            };
            located("postgresql", host, port, (user, password), database, [("sslmode", endpoint.tls.postgres())]).map_err(malformed)
        };
        match (connection, property) {
            (Connection::Identity(identity), property) => {
                let client = || identity.client.ok_or_else(|| absent(property));
                Ok(SecretString::from(match property {
                    Property::Issuer => identity.issuer.as_str(),
                    Property::DiscoveryUrl => identity.discovery.as_str(),
                    Property::JwksUrl => identity.jwks.as_str(),
                    Property::Audience => identity.audience,
                    Property::ClientId => client()?.id,
                    Property::ClientSecret => return client()?.secret.cloned().ok_or_else(|| absent(property)),
                    Property::Callback => client()?.callback.as_str(),
                    Property::Scopes => client()?.scopes.ok_or_else(|| absent(property))?,
                    Property::Tls => return Ok(SecretString::from((identity.issuer.scheme() == "https").to_string())),
                    _ => return Err(absent(property)),
                }))
            }
            (_, Property::Tls) => Ok(SecretString::from(tls().to_string())),
            (Connection::Database { .. } | Connection::Prefix { .. }, Property::Host) => Ok(SecretString::from(host_name(hostname()?))),
            (Connection::Database { .. } | Connection::Prefix { .. }, Property::Port) => Ok(SecretString::from(endpoint()?.port.to_string())),
            (Connection::Database { native_name, .. }, Property::User | Property::Database)
            | (Connection::Prefix { native_name, .. }, Property::User)
            | (Connection::Bucket { native_name, .. }, Property::Bucket)
            | (Connection::Stream { native_name, .. }, Property::Name) => Ok(SecretString::from(native_name)),
            (Connection::Database { password, .. } | Connection::Prefix { password, .. }, Property::Password) => Ok(password.clone()),
            (Connection::Database { native_name, password, .. } | Connection::Stream { native_name, password, .. }, Property::Url | Property::PoolUrl) =>
                pg(native_name, password, native_name),
            (Connection::Database { native_name, reader, .. }, Property::ReadUrl) => pg(&engine_role(native_name, EngineRole::Reader), reader, native_name),
            (Connection::Prefix { native_name, .. }, Property::Prefix) => Ok(SecretString::from(format!("{native_name}:"))),
            (Connection::Prefix { native_name, password }, Property::Url) =>
                located(if tls() { "rediss" } else { "redis" }, hostname()?, endpoint()?.port, (native_name, password), "", []).map_err(malformed),
            (Connection::Bucket { .. }, Property::Endpoint) => {
                let scheme = if tls() { "https" } else { "http" };
                let url = Url::parse(&format!("{scheme}://{}:{}", hostname()?, endpoint()?.port)).map_err(|source| malformed(source.to_string()))?;
                Ok(SecretString::from(url.origin().ascii_serialization()))
            }
            (Connection::Bucket { .. }, Property::Region) => endpoint()?.region.as_deref().map(SecretString::from).ok_or_else(|| absent(property)),
            (Connection::Bucket { id, .. }, Property::AccessKeyId) => Ok(id.clone()),
            (Connection::Bucket { secret, .. }, Property::SecretAccessKey) => Ok(secret.clone()),
            (Connection::Bucket { .. }, Property::ForcePathStyle) => {
                let path_style = !matches!(offering.provider(), Some(HostedService::AwsObjectStorage(_) | HostedService::DigitaloceanSpaces(_)));
                Ok(SecretString::from(path_style.to_string()))
            }
            (Connection::Bucket { .. }, Property::RequestChecksumCalculation) => Ok(SecretString::from(match offering.provider() {
                Some(HostedService::AwsObjectStorage(_)) => "WHEN_SUPPORTED",
                _ => "WHEN_REQUIRED",
            })),
            (Connection::Queue { .. } | Connection::Stream { .. }, Property::Store) =>
                engine.or_else(|| interface(category).instance.map(|(_, default)| default)).map(|selected| SecretString::from(selected.to_string())).ok_or_else(|| absent(property)),
            (Connection::Queue { role, database, password, .. }, Property::Url | Property::PoolUrl) =>
                pg(&resource_name(role, ServiceKind::RelationalDatabase), password, &resource_name(database, ServiceKind::RelationalDatabase)),
            (Connection::Queue { name, .. }, Property::Name) => Ok(SecretString::from(resource_name(name, ServiceKind::Queue))),
            (Connection::Stream { app, .. }, Property::App) => Ok(SecretString::from(app.to_string())),
            _ => Err(absent(property)),
        }
    };
    properties.into_iter().map(|(property, key)| value(property).map(|value| (key, value))).collect()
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
    let absent = || PlanError::unconnected(service(instance), format!("gives no connection value for {category}"));
    let published = match target {
        ServiceEndpoint::Hosted(endpoint) => return Ok(Cow::Borrowed(endpoint)),
        ServiceEndpoint::Identity => return Err(absent()),
        ServiceEndpoint::Machine(published) => published,
    };
    let engine = engine.ok_or_else(absent)?;
    let (proxy, remote) = match access {
        Access::Private { proxy, hosts } => (proxy, hosts.get(instance).copied().map(ip_host)),
        Access::Bridge { proxy } => (proxy, None),
        Access::Loopback => (None, Some(Host::Ipv4(Ipv4Addr::LOCALHOST))),
    };
    let bridge = remote.is_none() && interface(category).routing == Routing::Direct;
    let host = match (bridge, remote) {
        (true, _) => Host::Domain(instance.to_string()),
        (false, Some(host)) => host,
        (false, None) => {
            let proxy = proxy.ok_or_else(|| PlanError::unconnected(service(instance), "requires a proxy on this network"))?;
            Host::Domain(proxy.to_string())
        }
    };
    let catalog = ports(engine);
    let primary = match engine {
        ServiceEngine::Postgres => PORT,
        _ => catalog.first().copied().ok_or_else(absent)?,
    };
    let published = |port| if bridge { Some(port) } else { published.get(&port).copied() };
    let pooler = (engine == ServiceEngine::Postgres).then_some(POOLER_PORT);
    let missing = core::iter::once(primary).chain(pooler).filter(|&port| published(port).is_none()).collect::<Vec<_>>();
    match missing.as_slice() {
        [_, ..] => Err(PlanError::unpublished(instance, &missing)),
        [] => Ok(Cow::Owned(HostedEndpoint {
            host: host.clone(),
            port: published(primary).ok_or_else(absent)?,
            pool: pooler.and_then(published).map(|port| {
                let host = if bridge { Host::Domain(format!("{instance}-{POOLER}")) } else { host.clone() };
                PostgresPool::Shared { host, port }
            }),
            reader: (engine == ServiceEngine::Postgres).then(|| published(primary).map(|port| (host, port))).flatten(),
            region: (engine == ServiceEngine::Seaweedfs).then(|| REGION.to_owned()),
            tls: Tls::Disabled,
        })),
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
