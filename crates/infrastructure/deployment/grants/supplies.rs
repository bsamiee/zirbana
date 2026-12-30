use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use secrecy::SecretString;
use url::Host;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::machine::Capacity;
use zirbana::names::Name;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, Segment};
use zirbana::resource::connection::{Interface, Property};
use zirbana::route::Visibility;
use zirbana_placement::connection::{self, DatabaseEndpoint, Endpoint, Serving, unbracketed};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::Hosting;
use zirbana_postgres::connection::Pool;
use zirbana_reachability::paths::{Path, Server};
use zirbana_state::exchange::Home;

use crate::DeploymentError;
use crate::definition::values::public_url;
use crate::machines::{configuration, storage};
use crate::network::connectivity::Connectivity;
use crate::state::Snapshot;
use crate::state::grants::{Backends, Content, Credential, Login, ServedObject, Supply, Topology};
use crate::state::record::BucketKey;
use crate::state::work::Work;
use crate::state::work::databases::{Database, Share, ShareSettings};
use crate::state::work::servers::HostedServer;
use crate::state::work::storage::ReservedAddress;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(crate) struct ProgramConnection {
    pub values: BTreeMap<Property, SecretString>,
    pub certificate: Option<(String, String)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PRODUCER]

pub(super) fn homes(connectivity: &Connectivity<'_>) -> BTreeMap<Address, Home<Backends>> {
    let objects = connectivity.environment.grants.iter().map(|grant| &grant.from).chain(connectivity.state.grants.keys()).collect::<BTreeSet<_>>();
    let homes = objects.into_iter().filter_map(|object| {
        let home = match object.kind() {
            Kind::Database | Kind::Cache | Kind::Kv | Kind::Bucket => {
                let served = served(connectivity, object)?;
                Home { supply: supplied(connectivity, &served), server: Some(served) }
            }
            Kind::Process | Kind::Container => Home { server: None, supply: published(connectivity, object) },
            Kind::Machine => Home { server: None, supply: located(connectivity, object) },
            _ => return None,
        };
        Some((object.clone(), home))
    });
    homes.collect()
}

fn published(Connectivity { environment, placement, .. }: &Connectivity<'_>, object: &Address) -> Option<Supply> {
    let routes = placement.routes.iter().filter(|routed| routed.hostname.wildcard_domain().is_none());
    let mut answering = routes.filter(|routed| routed.route.visibility == Visibility::Public && routed.route.target.declared() == Some(object));
    let route = answering.next()?;
    let path = route.route.path.as_ref().map_or_default(ToString::to_string);
    [public_url(environment, route).ok()?, path].concat().parse().ok().map(Supply::PublicUrl)
}

fn located(Connectivity { environment, state, hosts, .. }: &Connectivity<'_>, object: &Address) -> Option<Supply> {
    let machine = environment.machines.iter().find(|machine| Address::from(&machine.id) == *object)?;
    if let Capacity::Ssh(server) = &machine.capacity {
        return Host::parse(server.host.as_ref()).ok().map(Supply::Host);
    }
    let address = match storage::reserved(environment, &machine.id).next() {
        Some(reserved) => state.outputs::<ReservedAddress>(&reserved)?.details.ip?,
        None => {
            let host = hosts.host(object)?;
            let is_translated = environment.subnets_for(&machine.id).any(|(_, subnet)| subnet.nat.is_some());
            let seen = host.egress.iter().flatten().filter(|_| !is_translated).map(IpNet::addr);
            let public = host.addresses.iter().copied().filter(IpAddr::is_global).chain(seen);
            public.chain(host.addresses.iter().copied()).next()?
        }
    };
    Some(Supply::Host(match address {
        IpAddr::V4(address) => Host::Ipv4(address),
        IpAddr::V6(address) => Host::Ipv6(address),
    }))
}

fn served(Connectivity { placement, state, .. }: &Connectivity<'_>, object: &Address) -> Option<ServedObject> {
    let home = state.services.home(object).map(|(instance, _)| instance);
    let instances = placement.resources.instances.iter().filter(|instance| home.is_none_or(|home| home == instance.name()));
    let placed = instances.flat_map(|instance| instance.shares.iter().map(move |share| (instance, share))).find(|(_, share)| share.owner == *object);
    placed.map_or_else(|| recorded(state, object), |(instance, share)| ServedObject::new(instance.name(), share, state))
}

pub(super) fn recorded(state: &Snapshot, object: &Address) -> Option<ServedObject> {
    let (instance, share) = state.services.home(object)?;
    let content = match state.work(object)? {
        Work::Database(Database { name, origin, .. }) => Content::Database(origin.id().unwrap_or(name).to_owned()),
        Work::Share(Share { name, origin, settings: ShareSettings::Bucket(_) }) => Content::Bucket(origin.id().unwrap_or(name).to_owned()),
        Work::Share(Share { settings: ShareSettings::Prefix, .. }) => Content::KeyValue,
        _ => return None,
    };
    Some(state.served(instance, share, content))
}

fn supplied(connectivity: &Connectivity<'_>, ServedObject { instance, share, content, has_certificate, .. }: &ServedObject) -> Option<Supply> {
    let instance = connectivity.placement.resources.instances.iter().find(|placed| *placed.name() == instance.0)?;
    let on = |machine: &Id<{ Kind::Machine }>| {
        let server = connectivity.state.services.member(instance.name(), Some(machine.name())).ok()?;
        let is_settled = [server.member.has_certificate, connectivity.certificate(instance, machine).is_some()] == [*has_certificate; 2];
        let applied = configuration::managed(connectivity.state, machine.name()).applied.into_iter().flatten();
        connectivity.lending(instance, machine, &applied.flat_map(|policy| policy.published).collect()).filter(|_| is_settled)
    };
    let hosted = || connectivity.state.outputs::<HostedServer>(&instance.address().child(Segment::Runtime))?.details.server();
    match (content, &instance.hosting) {
        (Content::Database(name), Hosting::Machines { .. }) => {
            let writer = connectivity.state.writer_of(instance)?;
            let standbys = instance.hosting.machines().filter(|machine| *machine != writer).filter_map(on).collect();
            Some(Supply::Database { name: name.clone(), topology: Topology::Cluster { writer: on(writer)?, standbys } })
        }
        (Content::Database(name), Hosting::Provider { .. }) => Some(Supply::Database { name: name.clone(), topology: Topology::Hosted(hosted()?) }),
        (Content::KeyValue, Hosting::Machines { .. }) => Some(Supply::KeyValue { namespace: share.clone(), server: on(connectivity.state.writer_of(instance)?)? }),
        (Content::Bucket(name), Hosting::Machines { .. }) => Some(Supply::Bucket { name: name.clone(), server: on(connectivity.state.writer_of(instance)?)? }),
        (Content::KeyValue | Content::Bucket(_), Hosting::Provider { .. }) | (Content::Database(_) | Content::KeyValue | Content::Bucket(_), Hosting::Unserved(_)) => None,
    }
}

// --- [CONSUMER]

impl Supply {
    pub(crate) const fn server(&self) -> Option<&Server<String, EnvironmentAddress>> {
        match self {
            Self::Database { topology: Topology::Cluster { writer: server, .. } | Topology::Hosted(server), .. } | Self::KeyValue { server, .. } | Self::Bucket { server, .. } => Some(server),
            Self::PublicUrl(_) | Self::Host(_) => None,
        }
    }

    pub(crate) fn connection(&self, name: &Name, credential: Option<&Credential>, path: Option<&Path<String>>, authorities: &str) -> Result<ProgramConnection, DeploymentError> {
        let (interface, object) = match self {
            Self::Database { name, .. } => (Interface::RelationalDatabase, name),
            Self::KeyValue { namespace, .. } => (Interface::KeyValue, namespace),
            Self::Bucket { name, .. } => (Interface::ObjectStorage, name),
            Self::PublicUrl(url) => return Ok(ProgramConnection { values: BTreeMap::from([(Property::PublicUrl, url.as_str().into())]), certificate: None }),
            Self::Host(host) => return Ok(ProgramConnection { values: BTreeMap::from([(Property::Host, unbracketed(host).into())]), certificate: None }),
        };
        let reader = engine_role(object, EngineRole::Reader);
        let serving = Serving { endpoint: path.and_then(|path| self.endpoint(path, credential)), credentials: credential.map_or_default(|credential| credential.by_login(object, &reader)) };
        let values = serving.values(name, (object, object), authorities, interface.properties().iter().copied())?;
        Ok(ProgramConnection { values, certificate: serving.certificate(name, authorities) })
    }

    fn endpoint(&self, path: &Path<String>, credential: Option<&Credential>) -> Option<Endpoint> {
        let endpoint = |kind| Endpoint::new(ServiceKind::Resource(kind), &path.endpoints);
        match self {
            Self::Database { name, .. } => {
                let database = endpoint(ResourceKind::Postgres)?.try_as_database()?;
                let named = if let Some(Credential::Database { pool, .. }) = credential { pool.clone() } else { None };
                let named = named.map(|pool| Pool::Named(BTreeMap::from([(name.clone(), BTreeMap::from([(name.clone(), pool)]))])));
                Some(Endpoint::Database(DatabaseEndpoint { pool: named.or(database.pool), ..database }))
            }
            Self::KeyValue { .. } => endpoint(ResourceKind::Kv),
            Self::Bucket { .. } => endpoint(ResourceKind::Bucket),
            Self::PublicUrl(_) | Self::Host(_) => None,
        }
    }
}

impl Credential {
    fn by_login<'login>(&'login self, object: &'login str, reader: &'login str) -> BTreeMap<&'login str, connection::Credential<'login>> {
        match self {
            Self::Database { login, reader: reading, .. } => BTreeMap::from([(object, login.into()), (reader, reading.as_ref().unwrap_or(login).into())]),
            Self::KeyValue(login) => BTreeMap::from([(object, login.into())]),
            Self::Bucket { key: BucketKey { id, secret }, .. } => BTreeMap::from([(object, connection::Credential::Key { id, secret })]),
        }
    }
}

impl<'login> From<&'login Login> for connection::Credential<'login> {
    fn from(Login { user, password }: &'login Login) -> Self { Self::Login { user, password } }
}
