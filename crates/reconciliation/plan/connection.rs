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
use zirbana_document::application::App;
use zirbana_document::catalog::postgres::{EngineRole, POOLER, POOLER_PORT, PORT, engine_role};
use zirbana_document::catalog::seaweedfs::REGION;
use zirbana_document::catalog::{InstancePort, Member, Property, Routing, interface, ports};
use zirbana_document::category::Category;
use zirbana_document::definition::Document;
use zirbana_document::error::Subject;
use zirbana_document::identity::{Owner, ProcessReference};
use zirbana_document::names::{Key, Name, VariableName};
use zirbana_document::provider::Form;
use zirbana_document::service::{QueueRole, Request, shared};

use crate::PlanError;
use crate::services::{Home, Instance, InstanceForm, Share, Work, spelled};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Connection<'share> {
    Database { spelling: &'share str, password: &'share SecretString, reader: &'share SecretString },
    Prefix { spelling: &'share str, password: &'share SecretString },
    Bucket { spelling: &'share str, id: &'share SecretString, secret: &'share SecretString },
    Queue { name: &'share Owner, role: &'share Owner, database: &'share Owner, password: &'share SecretString },
    Stream { spelling: &'share str, app: &'share Name, password: &'share SecretString },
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

#[derive(Debug)]
struct QueueBinding {
    name: Owner,
    database: Owner,
    role: Owner,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
        let homes = shares.flat_map(|(instance, share)| share.kind.work().filter_map(move |work| matches!(work.home, Home::Here { .. }).then_some((&work.name, (instance, share))))).collect();

        Self { instances, holders, homes }
    }

    #[must_use]
    pub fn work_database(&self, owner: &Owner) -> Option<&'definition Share> { self.homes.get(owner).map(|&(_, share)| share) }

    #[must_use]
    pub fn transfer_counts(&self) -> BTreeMap<&'definition Owner, usize> {
        self.transfers()
            .map(|(_, source, _, _, destination)| (&source.owner, &destination.owner))
            .sorted_unstable()
            .dedup()
            .flat_map(<[_; 2]>::from)
            .sorted_unstable()
            .dedup_with_count()
            .map(|(count, owner)| (owner, count))
            .collect()
    }

    pub(crate) fn transfers(&self) -> impl Iterator<Item = (&'definition Instance<P>, &'definition Share, &'definition Work, &'definition Instance<P>, &'definition Share)> {
        self.holders.values().flat_map(move |&(instance, share)| {
            share.kind.work().filter_map(move |work| {
                let &(target, home) = self.homes.get(&work.name)?;
                matches!(work.home, Home::There(_)).then_some((instance, share, work, target, home))
            })
        })
    }

    pub fn resolve(
        &self,
        app: &'definition App,
    ) -> impl ExactSizeIterator<Item = (&'definition Key, zirbana_document::application::connection::Connection<'definition>, Result<Binding<'definition, P>, PlanError>)> {
        app.connections().map(move |(key, need)| {
            let binding = self.bind(app, key, need.request);
            (key, need, binding)
        })
    }

    pub fn get(&self, app: &'definition App, key: &Key) -> Result<Option<Binding<'definition, P>>, PlanError> { app.needs.get(key).map(|request| self.bind(app, key, request)).transpose() }

    pub(crate) fn bind(&self, app: &App, key: &Key, request: &'definition Request) -> Result<Binding<'definition, P>, PlanError> {
        let Self { holders, .. } = self;
        let owner = Owner::App { app: app.id.clone(), key: key.clone() };
        let named = shared(request).map_or_else(|| owner.clone(), |name| Owner::Backend { name: name.clone() });
        let service = || {
            let sends = request.queue_role() == Some(QueueRole::Sender);
            let queue = match request {
                Request::Queue(_) | Request::Receive(_) => {
                    let sender = sends
                        .then(|| app.queue_database(key, &Subject::Backend))
                        .transpose()
                        .map_err(|refused| PlanError::Refused(NEVec::new(refused)))?
                        .flatten()
                        .map(|key| Owner::App { app: app.id.clone(), key: key.clone() });
                    let (database, role) = match (sends, sender.as_ref(), self.work_database(&named).map(|share| &share.owner)) {
                        (true, Some(database), Some(_)) => Ok((database, database)),
                        (true, None, Some(home)) => Ok((home, &owner)),
                        (false, _, Some(home)) => Ok((home, home)),
                        (_, _, None) => Err(PlanError::Unhomed { queue: named.clone() }),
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

impl<'definition, P: InstanceForm> Bindings<'definition, P> {
    #[must_use]
    pub fn needed(&self, app: &App) -> Vec<&'definition Instance<P>> {
        let origins = app.needs.iter().filter_map(|(key, request)| match self.bind(app, key, request) {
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
            .filter(|instance| reachable.contains(instance.name()) || instance.category == Category::ReverseProxy && proxied.clone().any(|service| service.placed.shares_host(&instance.placed)))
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
            let category = need.category;
            let variables = need.fields.into_iter().map(|field| (field.property, field.variable));
            let ServiceBinding { instance: selected, share, queue } = match binding? {
                Binding::Service(service) => service,
                Binding::Process(reference) => {
                    let (host, port) = match processes.get(reference) {
                        Some(address) => (ip_host(address.ip()), NonZero::new(address.port()).ok_or_else(|| PlanError::ProcessPort(reference.clone()))?),
                        None => {
                            let target = document
                                .apps
                                .iter()
                                .find(|declared| declared.id == reference.app)
                                .and_then(|declared| Some((declared, declared.process(&reference.process)?)))
                                .ok_or_else(|| PlanError::ProcessEndpoint(reference.clone()))?;
                            let host = match access {
                                Access::Loopback => Host::Ipv4(Ipv4Addr::LOCALHOST),
                                Access::Bridge { .. } | Access::Private { .. } => Host::Domain(reference.hostname().to_string()),
                            };
                            (host, target.0.serving_port(target.1).ok_or_else(|| PlanError::ProcessPort(reference.clone()))?)
                        }
                    };
                    let endpoint = Url::parse(&format!("http://{host}:{port}")).map_err(PlanError::Endpoint)?;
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
            let spelling = share.spelling.as_str();
            let instance = selected.name();
            let served = kept.get(instance).ok_or_else(|| PlanError::Unrecorded { instance: instance.clone() })?;
            let unlogged = |login: &str| PlanError::Unlogged { instance: instance.clone(), spelling: login.to_owned() };
            let password = |login: &str| match served.credentials.get(login) {
                Some(Credential::Password(password)) => Ok(*password),
                Some(Credential::Key { .. } | Credential::Identity(_)) | None => Err(unlogged(login)),
            };
            let connection = match need.request {
                Request::Postgres(_) => Ok(Connection::Database { spelling, password: password(spelling)?, reader: password(&engine_role(spelling, EngineRole::Reader))? }),
                Request::Cache | Request::Kv => Ok(Connection::Prefix { spelling, password: password(spelling)? }),
                Request::Bucket(_) => match served.credentials.get(spelling) {
                    Some(Credential::Key { id, secret }) => Ok(Connection::Bucket { spelling, id, secret }),
                    Some(Credential::Password(_) | Credential::Identity(_)) | None => Err(unlogged(spelling)),
                },
                Request::Stream(_) => Ok(Connection::Stream { spelling, app: app.id.name(), password: password(spelling)? }),
                Request::Queue(_) | Request::Receive(_) => queue.as_ref().map_or_else(
                    || Err(PlanError::Unvalued { instance: instance.clone(), category }),
                    |QueueBinding { name, role, database }| Ok(Connection::Queue { name, role, database, password: password(&spelled(role, Category::RelationalDatabase))? }),
                ),
                Request::Identity(_) => match served.credentials.get(spelling) {
                    Some(Credential::Identity(endpoint)) => Ok(Connection::Identity(*endpoint)),
                    Some(Credential::Key { .. } | Credential::Password(_)) | None => Err(unlogged(spelling)),
                },
                Request::Process(_) => Err(PlanError::Unvalued { instance: instance.clone(), category }),
            }?;
            addressed(connection, category, instance, &selected.placed, served.endpoint, access, variables)
        });
        let (values, failed): (Vec<_>, Vec<_>) = outcomes.partition_result();
        NEVec::try_from_vec(failed).map_or_else(|| Ok(values.into_iter().flatten().collect()), Err)
    }
}

pub fn outputs(connection: Connection<'_>, category: Category, instance: &Name, member: Member, loopback: &BTreeMap<NonZero<u16>, NonZero<u16>>) -> Result<Vec<(Property, SecretString)>, PlanError> {
    addressed(connection, category, instance, &member, ServiceEndpoint::Machine(loopback), Access::Loopback, interface(category).properties.iter().map(|&property| (property, property)))
}

fn addressed<K>(
    connection: Connection<'_>,
    category: Category,
    instance: &Name,
    form: &impl InstanceForm,
    target: ServiceEndpoint<'_>,
    access: Access<'_>,
    properties: impl IntoIterator<Item = (Property, K)>,
) -> Result<Vec<(K, SecretString)>, PlanError> {
    let member = form.member();
    let absent = |property| PlanError::Property { instance: instance.clone(), category, property };
    let endpoint = match connection {
        Connection::Identity(_) => None,
        _ => Some(endpoint(category, instance, member, target, access)?),
    };
    let value = |property| {
        let tls = || endpoint.as_ref().is_some_and(|endpoint| endpoint.tls != Tls::Disabled);
        let endpoint = || endpoint.as_ref().ok_or_else(|| absent(property));
        let hostname = || endpoint().map(|endpoint| &endpoint.host);
        let pg = |user: &str, password: &SecretString, database: &str| {
            let endpoint = endpoint()?;
            let direct = (&endpoint.host, endpoint.port, database);
            let pooled = || endpoint.pool.as_ref().and_then(|pool| pool.endpoint(database, user));
            let (host, port, database) = match (connection, property) {
                (_, Property::PoolUrl) => pooled().ok_or_else(|| absent(property))?,
                (Connection::Queue { .. } | Connection::Stream { .. }, Property::Url) => pooled().unwrap_or(direct),
                (_, Property::ReadUrl) => endpoint.reader.as_ref().map_or(direct, |(host, port)| (host, *port, database)),
                _ => direct,
            };
            located("postgresql", host, port, Some((user, password)), database, [("sslmode", endpoint.tls.postgres())])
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
            (Connection::Database { spelling, .. }, Property::User | Property::Database)
            | (Connection::Prefix { spelling, .. }, Property::User)
            | (Connection::Bucket { spelling, .. }, Property::Bucket)
            | (Connection::Stream { spelling, .. }, Property::Name) => Ok(SecretString::from(spelling)),
            (Connection::Database { password, .. } | Connection::Prefix { password, .. }, Property::Password) => Ok(password.clone()),
            (Connection::Database { spelling, password, .. }, Property::Url | Property::PoolUrl) | (Connection::Stream { spelling, password, .. }, Property::Url) => pg(spelling, password, spelling),
            (Connection::Database { spelling, reader, .. }, Property::ReadUrl) => pg(&engine_role(spelling, EngineRole::Reader), reader, spelling),
            (Connection::Prefix { spelling, .. }, Property::Prefix) => Ok(SecretString::from(format!("{spelling}:"))),
            (Connection::Prefix { spelling, password }, Property::Url) => located(if tls() { "rediss" } else { "redis" }, hostname()?, endpoint()?.port, Some((spelling, password)), "", []),
            (Connection::Bucket { .. }, Property::Endpoint) => {
                let scheme = if tls() { "https" } else { "http" };
                let url = Url::parse(&format!("{scheme}://{}:{}", hostname()?, endpoint()?.port)).map_err(PlanError::Endpoint)?;
                Ok(SecretString::from(url.origin().ascii_serialization()))
            }
            (Connection::Bucket { .. }, Property::Region) => endpoint()?.region.as_deref().map(SecretString::from).ok_or_else(|| absent(property)),
            (Connection::Bucket { id, .. }, Property::AccessKeyId) => Ok(id.clone()),
            (Connection::Bucket { secret, .. }, Property::SecretAccessKey) => Ok(secret.clone()),
            (Connection::Bucket { .. }, Property::ForcePathStyle) => {
                let path_style = !matches!(form.vendor(), Some(Form::AwsObjectStorage(_) | Form::DigitaloceanSpaces(_)));
                Ok(SecretString::from(path_style.to_string()))
            }
            (Connection::Bucket { .. }, Property::RequestChecksumCalculation) => Ok(SecretString::from(match form.vendor() {
                Some(Form::AwsObjectStorage(_)) => "WHEN_SUPPORTED",
                _ => "WHEN_REQUIRED",
            })),
            (Connection::Queue { .. } | Connection::Stream { .. }, Property::Store) =>
                member.or_else(|| interface(category).instance.map(|(_, default)| default)).map(|selected| SecretString::from(selected.to_string())).ok_or_else(|| absent(property)),
            (Connection::Queue { role, database, password, .. }, Property::Url) => pg(&spelled(role, Category::RelationalDatabase), password, &spelled(database, Category::RelationalDatabase)),
            (Connection::Queue { name, .. }, Property::Name) => Ok(SecretString::from(spelled(name, Category::Queue))),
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

fn endpoint<'target>(category: Category, instance: &Name, member: Option<Member>, target: ServiceEndpoint<'target>, access: Access<'_>) -> Result<Cow<'target, HostedEndpoint>, PlanError> {
    let absent = || PlanError::Unvalued { instance: instance.clone(), category };
    let published = match target {
        ServiceEndpoint::Hosted(endpoint) => return Ok(Cow::Borrowed(endpoint)),
        ServiceEndpoint::Identity => return Err(absent()),
        ServiceEndpoint::Machine(published) => published,
    };
    let member = member.ok_or_else(absent)?;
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
            let proxy = proxy.ok_or_else(|| PlanError::Proxy { instance: instance.clone() })?;
            Host::Domain(proxy.to_string())
        }
    };
    let catalog = ports(member);
    let primary = match member {
        Member::Postgres => PORT,
        _ => catalog.first().copied().ok_or_else(absent)?,
    };
    let published = |port| if bridge { Some(port) } else { published.get(&port).copied() };
    let pooler = (member == Member::Postgres).then_some(POOLER_PORT);
    let missing = core::iter::once(primary).chain(pooler).filter(|&port| published(port).is_none()).map(|port| InstancePort { instance: instance.clone(), port });
    match NEVec::try_from_vec(missing.collect()) {
        Some(ports) => Err(PlanError::Unported { ports }),
        None => Ok(Cow::Owned(HostedEndpoint {
            host: host.clone(),
            port: published(primary).ok_or_else(absent)?,
            pool: pooler.and_then(published).map(|port| {
                let host = if bridge { Host::Domain(format!("{instance}-{POOLER}")) } else { host.clone() };
                PostgresPool::Shared { host, port }
            }),
            reader: (member == Member::Postgres).then(|| published(primary).map(|port| (host, port))).flatten(),
            region: (member == Member::Seaweedfs).then(|| REGION.to_owned()),
            tls: Tls::Disabled,
        })),
    }
}

fn located<'query>(
    scheme: &str,
    host: &Host<String>,
    port: NonZero<u16>,
    credentials: Option<(&str, &SecretString)>,
    path: &str,
    query: impl IntoIterator<Item = (&'query str, &'query str)>,
) -> Result<SecretString, PlanError> {
    let mut url = Url::parse(&format!("{scheme}://{host}:{port}")).map_err(PlanError::Endpoint)?;
    credentials
        .map(|(user, password)| {
            let endpoint = || PlanError::Credentials { endpoint: url::Origin::Tuple(scheme.to_owned(), host.clone(), port.get()) };
            url.set_username(user).map_err(|()| endpoint())?;
            url.set_password(Some(password.expose_secret())).map_err(|()| endpoint())
        })
        .transpose()?;
    match path {
        "" => url.set_path(""),
        segment => {
            url.path_segments_mut().map_err(|()| PlanError::Endpoint(url::ParseError::RelativeUrlWithCannotBeABaseBase))?.push(segment);
        }
    }
    let mut pairs = query.into_iter().peekable();
    match pairs.peek() {
        None => {}
        Some(_) => {
            url.query_pairs_mut().extend_pairs(pairs);
        }
    }
    Ok(SecretString::from(String::from(url)))
}
