use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use secrecy::SecretString;
use url::Host;
use zirbana::machine::Capacity;
use zirbana::names::Name;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, RecordedAddress, Segment};
use zirbana::resource::connection::Property;
use zirbana::route::Visibility;
use zirbana_placement::connection::{self, DatabaseEndpoint, Endpoint, Serving, unbracketed};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{Hosting, ShareKind};
use zirbana_postgres::connection::Pool;
use zirbana_reachability::paths::{Path, Server};
use zirbana_state::exchange::{Connection, Home};

use crate::DeploymentError;
use crate::definition::values::public_url;
use crate::machines::storage;
use crate::network::connectivity::Connectivity;
use crate::state::Snapshot;
use crate::state::grants::{Backends, Content, Credential, Login, ServedObject, Supply};
use crate::state::record::BucketKey;
use crate::state::work::databases::Share;
use crate::state::work::servers::HostedServer;
use crate::state::work::storage::ReservedAddress;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(super) struct ProgramConnection {
    pub values: BTreeMap<Property, SecretString>,
    pub certificate: Option<(String, String)>,
}

impl ProgramConnection {
    pub(super) fn new(contract: &RecordedAddress, connection: &Connection<Backends>, path: Option<&Path<String>>, authorities: &str) -> Result<Self, DeploymentError> {
        let Connection { terms, supply, credential, .. } = connection;
        let (kind, object) = match supply {
            Supply::Service { kind, name, .. } => (*kind, name),
            Supply::PublicUrl(url) => return Ok(Self { values: BTreeMap::from([(Property::PublicUrl, url.as_str().into())]), certificate: None }),
            Supply::Host(host) => return Ok(Self { values: BTreeMap::from([(Property::Host, unbracketed(host).into())]), certificate: None }),
        };
        let endpoint = path.and_then(|path| Endpoint::new(kind, &path.endpoints)).map(|endpoint| match (endpoint, credential) {
            (Endpoint::Database(database), Some(Credential::Database { pool: Some(pool), .. })) => {
                let pool = Pool::Named(BTreeMap::from([(object.clone(), BTreeMap::from([(object.clone(), pool.clone())]))]));
                Endpoint::Database(DatabaseEndpoint { pool: Some(pool), ..database })
            }
            (endpoint, _) => endpoint,
        });
        let (name, reader) = (Name::try_new(format!("grant-{}", contract.revision.unwrap_or_default()))?, engine_role(object, EngineRole::Reader));
        let serving = Serving { endpoint, credentials: credential.as_ref().map_or_default(|credential| credential.by_login(object, &reader)) };
        let values = serving.values(&name, (object, object), authorities, terms.fields.keys().copied())?;
        Ok(Self { values, certificate: serving.certificate(&name, authorities) })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PRODUCER]

pub(super) fn homes(connectivity: &Connectivity<'_>, objects: BTreeSet<&Address>) -> BTreeMap<Address, Home<Backends>> {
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

fn published(connectivity: &Connectivity<'_>, object: &Address) -> Option<Supply> {
    let (environment, placement) = (connectivity.environment, connectivity.placement);
    let routes = placement.routes.iter().filter(|routed| routed.hostname.wildcard_domain().is_none());
    let mut answering = routes.filter(|routed| routed.route.visibility == Visibility::Public && routed.route.target.declared() == Some(object));
    let route = answering.next()?;
    let path = route.route.path.as_ref().map_or_default(ToString::to_string);
    [public_url(environment, route).ok()?, path].concat().parse().ok().map(Supply::PublicUrl)
}

fn located(connectivity: &Connectivity<'_>, object: &Address) -> Option<Supply> {
    let (environment, state, hosts) = (connectivity.environment, connectivity.state, &connectivity.hosts);
    let machine = environment.machines.iter().find(|machine| Address::from(&machine.id) == *object)?;
    if let Capacity::Ssh(server) = &machine.capacity {
        return Host::parse(server.host.as_ref()).ok().map(Supply::Host);
    }
    let address = match storage::reserved(environment, &machine.id).next() {
        Some(reserved) => state.outputs::<ReservedAddress>(&reserved)?.details?,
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
    let recorded = state.work_of::<Share>(object)?;
    let content = match recorded.kind {
        ShareKind::Database { .. } => Content::Database(recorded.object().to_owned()),
        ShareKind::Bucket(_) => Content::Bucket(recorded.object().to_owned()),
        ShareKind::Prefix => Content::KeyValue,
        ShareKind::Identity(_) => return None,
    };
    Some(state.served(instance, share, content))
}

fn supplied(connectivity: &Connectivity<'_>, ServedObject { instance, share, content, has_certificate, .. }: &ServedObject) -> Option<Supply> {
    let instance = connectivity.placement.resources.instances.iter().find(|placed| *placed.name() == instance.0)?;
    let on = |machine: &Id<{ Kind::Machine }>| {
        let server = connectivity.state.services.member(instance.name(), Some(machine.name())).ok()?;
        let is_settled = [server.member.has_certificate, connectivity.certificate(instance, machine).is_some()] == [*has_certificate; 2];
        let applied = connectivity.state.managed(machine.name()).applied.unwrap_or(const { &zirbana_firewall::Policy::NONE });
        connectivity.lending(instance, machine, &applied.published).filter(|_| is_settled)
    };
    let (writer, standbys, is_hosted) = match (&instance.hosting, content) {
        (Hosting::Machines { .. }, _) => {
            let writer = connectivity.state.writer_of(instance)?;
            (on(writer)?, instance.hosting.machines().filter(|machine| *machine != writer).filter_map(on).collect(), false)
        }
        (Hosting::Provider { .. }, Content::Database(_)) => (connectivity.state.outputs::<HostedServer>(&instance.address().child(Segment::Runtime))?.details.server()?, Vec::new(), true),
        (Hosting::Provider { .. }, Content::KeyValue | Content::Bucket(_)) | (Hosting::Unserved(_), _) => return None,
    };
    let name = match content {
        Content::Database(name) | Content::Bucket(name) => name,
        Content::KeyValue => share,
    };
    Some(Supply::Service { kind: instance.category, name: name.clone(), writer, standbys, is_hosted })
}

// --- [CONSUMER]

impl Supply {
    pub(crate) const fn server(&self) -> Option<&Server<String, EnvironmentAddress>> {
        match self {
            Self::Service { writer, .. } => Some(writer),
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
