use core::borrow::Borrow;
use core::iter;
use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use petgraph::graphmap::DiGraphMap;
use petgraph::visit::{Dfs, Walker};
use secrecy::{ExposeSecret, SecretString};
use url::{Host, Url};
use zirbana_document::catalog::postgres::{EngineRole, POOLER, engine_role};
use zirbana_document::catalog::seaweedfs::REGION;
use zirbana_document::application::{App, Need};
use zirbana_document::catalog::{Member, Property, Routing, interface, ports};
use zirbana_document::category::Category;
use zirbana_document::definition::Document;
use zirbana_document::error::Subject;
use zirbana_document::identity::{Owner, ProcessReference};
use zirbana_document::names::{Key, Name, VariableName};
use zirbana_document::service::{QueueRole, Request, shared};

use crate::shares::{Home, Share, spelled};
use crate::instances::Instance;
use crate::error::PlanError;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Front {
    pub name: Name,
    pub listen: NonZero<u16>,
    pub upstream: NonZero<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("port {port} of `{instance}`")]
pub struct InstancePort {
    pub instance: Name,
    pub port: NonZero<u16>,
}

#[derive(Debug, Clone, Copy)]
pub enum Connection<'share> {
    Database { spelling: &'share str, password: &'share SecretString, reader: &'share SecretString },
    Prefix { spelling: &'share str, password: &'share SecretString },
    Bucket { spelling: &'share str, id: &'share SecretString, secret: &'share SecretString },
    Queue { name: &'share Owner, role: &'share Owner, database: &'share Owner, password: &'share SecretString },
    Stream { spelling: &'share str, app: &'share Name, password: &'share SecretString },
}

#[derive(Debug, Clone, Copy)]
pub enum Credential<'kept> {
    Password(&'kept SecretString),
    Key { id: &'kept SecretString, secret: &'kept SecretString },
}

#[derive(Debug, Clone, Copy)]
pub enum Access<'network> {
    Loopback,
    Bridge { proxy: Option<&'network Name> },
    Private { proxy: Option<&'network Name>, hosts: &'network BTreeMap<Name, IpAddr> },
}

#[derive(Debug, Clone)]
pub struct Serving<'kept> {
    pub ports: &'kept BTreeMap<NonZero<u16>, NonZero<u16>>,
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

#[must_use]
pub fn needed<P, I: Borrow<Instance<P>>>(app: &App, instances: Vec<I>) -> Vec<I> {
    let buckets = app
        .needs
        .values()
        .filter_map(|request| match request {
            Request::Bucket(objects) => objects.name.as_ref(),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    let own = |owner: &Owner| match owner {
        Owner::App { app: of, key: _ } => *of == app.id,
        Owner::Backend { name } => buckets.contains(name),
    };
    let sends = app.needs.values().filter(|need| need.queue_role() == Some(QueueRole::Sender)).filter_map(shared).collect::<BTreeSet<_>>();
    let work = instances.iter().map(Borrow::borrow).enumerate().flat_map(|(index, instance)| instance.shares.iter().flat_map(move |share| share.kind.work().map(move |row| (index, row))));
    let (local, remote): (Vec<_>, Vec<_>) = work.partition(|(_, row)| matches!(row.home, Home::Here { .. }));
    let homes = local.into_iter().map(|(index, row)| (&row.name, index)).collect::<BTreeMap<_, _>>();
    let targets = remote.into_iter().filter_map(|(index, row)| Some((Some(index), Some(*homes.get(&row.name)?))));
    let own = instances.iter().map(Borrow::borrow).positions(|instance| instance.shares.iter().any(|share| own(&share.owner)));
    let direct = sends.into_iter().filter_map(|name| homes.get(&Owner::Backend { name: name.clone() }).copied());
    let roots = own.chain(direct).map(|index| (None, Some(index)));
    let graph = DiGraphMap::<_, ()>::from_edges(roots.chain(targets));
    let reachable = Dfs::new(&graph, None).iter(&graph).flatten().collect::<BTreeSet<_>>();
    let (held, rest): (Vec<_>, Vec<_>) = instances.into_iter().enumerate().partition_map(|(index, instance)| if reachable.contains(&index) { Either::Left(instance) } else { Either::Right(instance) });
    let proxied = held.iter().map(Borrow::borrow).any(|instance| matches!(interface(instance.category).routing, Routing::Proxied));
    let fronting = rest.into_iter().filter(|instance| {
        let category = instance.borrow().category;
        proxied && category == Category::ReverseProxy
    });
    iter::chain(held, fronting).collect()
}

pub fn bindings<'definition, P>(
    app: &'definition App,
    instances: &'definition [Instance<P>],
) -> impl Iterator<Item = (&'definition Key, Need<'definition>, Result<Binding<'definition, P>, PlanError>)> {
    let index = BindingIndex::new(instances);
    app.given().map(move |(key, need)| index.bind(app, key, need))
}

#[derive(Debug)]
pub struct BindingIndex<'definition, P> {
    holders: BTreeMap<&'definition Owner, (&'definition Instance<P>, &'definition Share)>,
    homes: BTreeMap<&'definition Owner, &'definition Owner>,
}

impl<'definition, P> BindingIndex<'definition, P> {
    #[must_use]
    pub fn new(instances: &'definition [Instance<P>]) -> Self {
        let shares = instances.iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance, share)));
        let holders = shares.clone().map(|(instance, share)| (&share.owner, (instance, share))).collect::<BTreeMap<_, _>>();
        let homes = shares.flat_map(|(_, share)| share.kind.homed().map(move |(queue, _)| (queue, &share.owner))).collect::<BTreeMap<_, _>>();
        Self { holders, homes }
    }

    pub fn resolve(&self, app: &'definition App) -> impl Iterator<Item = (&'definition Key, Need<'definition>, Result<Binding<'definition, P>, PlanError>)> {
        app.given().map(move |(key, need)| self.bind(app, key, need))
    }

    fn bind(&self, app: &App, key: &'definition Key, need: Need<'definition>) -> (&'definition Key, Need<'definition>, Result<Binding<'definition, P>, PlanError>) {
        let Self { holders, homes } = self;
        let owner = Owner::App { app: app.id.clone(), key: key.clone() };
        let named = shared(&need.request).map_or_else(|| owner.clone(), |name| Owner::Backend { name: name.clone() });
        let binding = (|| {
            match &need.request {
                Cow::Borrowed(Request::Process(reference)) => return Ok(Binding::Process(reference)),
                _ => {}
            }
            let sends = need.request.queue_role() == Some(QueueRole::Sender);
            let queue = match &*need.request {
                Request::Queue(_) | Request::Receive(_) => {
                    let sender = sends
                        .then(|| app.queue_database(key, &Subject::Backend))
                        .transpose()
                        .map_err(|refused| PlanError::Refused(NEVec::new(refused)))?
                        .flatten()
                        .map(|key| Owner::App { app: app.id.clone(), key: key.clone() });
                    let (database, role) = match (sends, sender.as_ref(), homes.get(&named).copied()) {
                        (true, Some(database), _) => Ok((database, database)),
                        (true, None, Some(home)) => Ok((home, &owner)),
                        (false, _, Some(home)) => Ok((home, home)),
                        (_, _, None) => Err(PlanError::Unhomed { queue: named.clone() }),
                    }?;
                    Some(QueueBinding { name: named.clone(), database: database.clone(), role: role.clone() })
                }
                _ => None,
            };
            let holder = match (&*need.request, &queue) {
                (_, Some(queue)) => &queue.database,
                (Request::Bucket(_), None) => &named,
                (_, None) => &owner,
            };
            let &(instance, share) = holders.get(holder).ok_or_else(|| PlanError::Unbound { owner: holder.clone() })?;
            Ok(Binding::Service(ServiceBinding { instance, share, queue }))
        })();
        (key, need, binding)
    }
}

pub fn connected(document: &Document, app: &App, needed: &[Instance], kept: &BTreeMap<Name, Serving<'_>>, access: Access<'_>) -> Result<Vec<(VariableName, SecretString)>, NEVec<PlanError>> {
    let bindings = BindingIndex::new(needed);
    let outcomes = bindings.resolve(app).map(|(_, Need { category, member: _, client_type: _, variable: _, variables, request }, binding)| {
        let ServiceBinding { instance: selected, share, queue } = match binding? {
            Binding::Service(service) => service,
            Binding::Process(reference) => {
                let port = document
                    .apps
                    .iter()
                    .find(|app| app.id == reference.app)
                    .and_then(|app| app.process(&reference.process))
                    .and_then(zirbana_document::application::Process::serving_port)
                    .ok_or_else(|| PlanError::ProcessPort(reference.clone()))?;
                let host = match access {
                    Access::Loopback => Ipv4Addr::LOCALHOST.to_string(),
                    Access::Bridge { .. } | Access::Private { .. } => reference.hostname().to_string(),
                };
                let endpoint = Url::parse(&format!("http://{host}:{port}")).map_err(PlanError::Endpoint)?;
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
        let (instance, member) = (selected.name(), selected.placed);
        let served = kept.get(instance).ok_or_else(|| PlanError::Unrecorded { instance: instance.clone() })?;
        let unlogged = |login: &str| PlanError::Unlogged { instance: instance.clone(), spelling: login.to_owned() };
        let password = |login: &str| match served.credentials.get(login) {
            Some(Credential::Password(password)) => Ok(*password),
            Some(Credential::Key { id: _, secret: _ }) | None => Err(unlogged(login)),
        };
        let connection = match &request {
            Request::Postgres(_) => Ok(Connection::Database { spelling, password: password(spelling)?, reader: password(&engine_role(spelling, EngineRole::Reader))? }),
            Request::Cache | Request::Kv => Ok(Connection::Prefix { spelling, password: password(spelling)? }),
            Request::Bucket(_) => match served.credentials.get(spelling) {
                Some(Credential::Key { id, secret }) => Ok(Connection::Bucket { spelling, id, secret }),
                Some(Credential::Password(_)) | None => Err(unlogged(spelling)),
            },
            Request::Stream(_) => Ok(Connection::Stream { spelling, app: app.id.name(), password: password(spelling)? }),
            Request::Queue(_) | Request::Receive(_) => queue.as_ref().map_or_else(
                || Err(PlanError::Unvalued { instance: instance.clone(), category }),
                |QueueBinding { name, role, database }| Ok(Connection::Queue { name, role, database, password: password(&spelled(role, Category::RelationalDatabase))? }),
            ),
            Request::Identity(_) | Request::Process(_) => Err(PlanError::Unvalued { instance: instance.clone(), category }),
        }?;
        let mut values = addressed(connection, instance, member, served.ports, access)?.into_iter().collect::<BTreeMap<_, _>>();
        let named = variables.into_iter().map(|(property, variable)| values.remove(&property).map(|value| (variable, value)));
        named.collect::<Option<Vec<_>>>().ok_or_else(|| PlanError::Unvalued { instance: instance.clone(), category })
    });
    let (values, failed): (Vec<_>, Vec<_>) = outcomes.partition_result();
    NEVec::try_from_vec(failed).map_or_else(|| Ok(values.into_iter().flatten().collect()), Err)
}

pub fn outputs(connection: Connection<'_>, instance: &Name, member: Member, loopback: &BTreeMap<NonZero<u16>, NonZero<u16>>) -> Result<Vec<(Property, SecretString)>, PlanError> {
    addressed(connection, instance, member, loopback, Access::Loopback)
}

fn addressed(connection: Connection<'_>, instance: &Name, member: Member, loopback: &BTreeMap<NonZero<u16>, NonZero<u16>>, access: Access<'_>) -> Result<Vec<(Property, SecretString)>, PlanError> {
    const DIRECT: &str = "sslmode=disable";
    let unvalued = |category| PlanError::Unvalued { instance: instance.clone(), category };
    let located = |scheme: &str, host: &Host<String>, user: &str, key: &SecretString, port: NonZero<u16>, path: &str, query: Option<&str>| {
        let mut url = Url::parse(&format!("{scheme}://{host}:{port}")).map_err(PlanError::Endpoint)?;
        let unsupported = || PlanError::Credentials { endpoint: url::Origin::Tuple(scheme.to_owned(), host.clone(), port.get()) };
        url.set_username(user).map_err(|()| unsupported())?;
        url.set_password(Some(key.expose_secret())).map_err(|()| unsupported())?;
        url.set_path(path);
        url.set_query(query);
        Ok::<_, PlanError>(String::from(url))
    };
    let category = match connection {
        Connection::Database { .. } => Category::RelationalDatabase,
        Connection::Prefix { spelling: _, password: _ } => Category::Cache,
        Connection::Bucket { spelling: _, id: _, secret: _ } => Category::ObjectStorage,
        Connection::Queue { name: _, role: _, database: _, password: _ } => Category::Queue,
        Connection::Stream { spelling: _, app: _, password: _ } => Category::Stream,
    };
    let unvalued = || unvalued(category);
    let routing = interface(category).routing;
    let remote = match access {
        Access::Private { hosts, .. } => hosts.get(instance).map(|&address| match address {
            IpAddr::V4(address) => Host::Ipv4(address),
            IpAddr::V6(address) => Host::Ipv6(address),
        }),
        _ => None,
    };
    let (host, pool_host, published) = match (access, routing, remote) {
        (Access::Bridge { .. } | Access::Private { .. }, Routing::Direct, None) => {
            let host = Host::Domain(instance.to_string());
            let pool_host = match member {
                Member::Postgres => Host::Domain(format!("{instance}-{POOLER}")),
                _ => host.clone(),
            };
            (host, pool_host, ports(member).to_vec())
        }
        (access, _, remote) => {
            let (published, unported): (Vec<_>, Vec<_>) = ports(member).iter().partition_map(|port| match loopback.get(port) {
                Some(kept) => Either::Left(*kept),
                None => Either::Right(InstancePort { instance: instance.clone(), port: *port }),
            });
            NEVec::try_from_vec(unported).map_or(Ok(()), |ports| Err(PlanError::Unported { ports }))?;
            let host = match (access, remote) {
                (_, Some(host)) => Ok(host),
                (Access::Loopback, None) => Ok(Host::Ipv4(Ipv4Addr::LOCALHOST)),
                (Access::Bridge { proxy } | Access::Private { proxy, .. }, None) => proxy.map(|proxy| Host::Domain(proxy.to_string())).ok_or_else(unvalued),
            }?;
            (host.clone(), host, published)
        }
    };
    let hostname = || match &host {
        Host::Domain(name) => name.clone(),
        Host::Ipv4(address) => address.to_string(),
        Host::Ipv6(address) => address.to_string(),
    };
    let given = match (connection, published.as_slice()) {
        (Connection::Database { spelling, password, reader }, &[server, pooler]) => Ok(vec![
            (Property::Host, hostname()),
            (Property::Port, server.to_string()),
            (Property::User, spelling.to_owned()),
            (Property::Password, password.expose_secret().to_owned()),
            (Property::Database, spelling.to_owned()),
            (Property::Url, located("postgresql", &host, spelling, password, server, spelling, Some(DIRECT))?),
            (Property::PoolUrl, located("postgresql", &pool_host, spelling, password, pooler, spelling, Some(DIRECT))?),
            (Property::ReadUrl, located("postgresql", &host, &engine_role(spelling, EngineRole::Reader), reader, server, spelling, Some(DIRECT))?),
        ]),
        (Connection::Prefix { spelling, password }, &[port]) => Ok(vec![
            (Property::Host, hostname()),
            (Property::Port, port.to_string()),
            (Property::User, spelling.to_owned()),
            (Property::Password, password.expose_secret().to_owned()),
            (Property::Prefix, format!("{spelling}:")),
            (Property::Url, located("redis", &host, spelling, password, port, "", None)?),
        ]),
        (Connection::Bucket { spelling, id, secret }, &[port]) => Ok(vec![
            (Property::Endpoint, format!("http://{host}:{port}")),
            (Property::Region, REGION.to_owned()),
            (Property::Bucket, spelling.to_owned()),
            (Property::AccessKeyId, id.expose_secret().to_owned()),
            (Property::SecretAccessKey, secret.expose_secret().to_owned()),
        ]),
        (Connection::Queue { name, role, database, password }, &[_, pooler]) => {
            let (role, database) = (spelled(role, Category::RelationalDatabase), spelled(database, Category::RelationalDatabase));
            let url = located("postgresql", &pool_host, &role, password, pooler, &database, Some(DIRECT))?;
            Ok(vec![(Property::Store, member.to_string()), (Property::Url, url), (Property::Name, spelled(name, Category::Queue))])
        }
        (Connection::Stream { spelling, app, password }, &[_, pooler]) => {
            let url = located("postgresql", &pool_host, spelling, password, pooler, spelling, Some(DIRECT))?;
            Ok(vec![(Property::Store, member.to_string()), (Property::Url, url), (Property::Name, spelling.to_owned()), (Property::App, app.to_string())])
        }
        (
            Connection::Database { .. }
            | Connection::Prefix { spelling: _, password: _ }
            | Connection::Bucket { spelling: _, id: _, secret: _ }
            | Connection::Queue { name: _, role: _, database: _, password: _ }
            | Connection::Stream { spelling: _, app: _, password: _ },
            _,
        ) => Err(unvalued()),
    }?;
    let mut given = iter::chain(given, [(Property::Tls, false.to_string())]).collect::<BTreeMap<_, _>>();
    let ordered = interface(category).properties.iter().map(|property| given.remove(property).map(|value| (*property, SecretString::from(value))));
    ordered.collect::<Option<Vec<_>>>().ok_or_else(unvalued)
}
