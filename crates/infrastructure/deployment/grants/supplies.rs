use std::collections::{BTreeMap, BTreeSet};

use secrecy::SecretString;
use url::Host;
use zirbana::declaration::Lookup;
use zirbana::grant::KnownSince;
use zirbana::machine::Capacity;
use zirbana::names::Name;
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind, RecordedAddress, Segment};
use zirbana::resource::connection::Property;
use zirbana_placement::connection::{self, DatabaseEndpoint, Endpoint, Serving};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::Hosting;
use zirbana_postgres::connection::Pool;
use zirbana_reachability::paths::{Path, Server, ip_host, unbracketed};
use zirbana_state::exchange::{Connection, Home};

use crate::DeploymentError;
use crate::machines::storage;
use crate::network::connectivity::Connectivity;
use crate::state::Snapshot;
use crate::state::grants::{Backends, Content, Credential, LentService, ServedObject, Supply};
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
            Supply::Service(LentService { kind, name, .. }) => (*kind, name),
            Supply::PublicUrl(url) => return Ok(Self { values: BTreeMap::from([(Property::PublicUrl, url.as_str().into())]), certificate: None }),
            Supply::Host(host) => return Ok(Self { values: BTreeMap::from([(Property::Host, unbracketed(host).into())]), certificate: None }),
        };
        let (name, reader) = (format!("grant-{}", contract.revision.unwrap_or_default()).parse::<Name>()?, engine_role(object, EngineRole::Reader));
        let (credentials, pool): (BTreeMap<&str, connection::Credential<'_>>, _) = match credential {
            Some(Credential::Database { login, reader: reading, pool }) =>
                (BTreeMap::from([(object.as_str(), login.into()), (reader.as_str(), reading.as_ref().unwrap_or(login).into())]), pool.as_ref()),
            Some(Credential::KeyValue(login)) => (BTreeMap::from([(object.as_str(), login.into())]), None),
            Some(Credential::Bucket { key, .. }) => (BTreeMap::from([(object.as_str(), key.into())]), None),
            None => (BTreeMap::new(), None),
        };
        let endpoint = path.and_then(|path| Endpoint::new(kind, &path.endpoints)).map(|endpoint| match (endpoint, pool) {
            (Endpoint::Database(database), Some(pool)) => {
                let pool = Pool::Named(BTreeMap::from([(object.clone(), BTreeMap::from([(object.clone(), pool.clone())]))]));
                Endpoint::Database(DatabaseEndpoint { pool: Some(pool), ..database })
            }
            (endpoint, _) => endpoint,
        });
        let serving = Serving { endpoint, credentials };
        let values = serving.values(&name, (object, object), authorities, terms.fields.iter().copied())?;
        Ok(Self { values, certificate: serving.certificate(&name, authorities) })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PRODUCER]

pub(super) fn homes(connectivity: &Connectivity<'_>, objects: BTreeSet<&Address>) -> BTreeMap<Address, Home<Backends>> {
    let homes = objects.into_iter().filter_map(|object| {
        let home = match KnownSince::of(object.kind())? {
            KnownSince::Login => {
                let served = served(connectivity, object)?;
                Home { supply: supplied(connectivity, &served), server: Some(served) }
            }
            KnownSince::Definition => Home { server: None, supply: published(connectivity, object) },
            KnownSince::Order => Home { server: None, supply: located(connectivity, object) },
        };
        Some((object.clone(), home))
    });
    homes.collect()
}

pub(super) fn recorded(state: &Snapshot, object: &Address) -> Option<ServedObject> {
    let (instance, _) = state.services.home(object)?;
    ServedObject::new(instance, &state.work_of::<Share>(object)?.declared, state)
}

fn published(connectivity: &Connectivity<'_>, object: &Address) -> Option<Supply> {
    connectivity.placement.routes.iter().find(|routed| routed.publishes(object))?;
    connectivity.public_url(object).ok()?.parse().ok().map(Supply::PublicUrl)
}

fn located(connectivity: &Connectivity<'_>, object: &Address) -> Option<Supply> {
    let (environment, state, hosts) = (connectivity.environment, connectivity.state, &connectivity.hosts);
    let machine = environment.machines.find(object)?;
    if let Capacity::Ssh(server) = &machine.capacity {
        return Host::parse(server.host.as_ref()).ok().map(Supply::Host);
    }
    let address = match storage::reserved(environment, &machine.id).next() {
        Some(reserved) => state.outputs::<ReservedAddress>(&reserved)?.details?,
        None => {
            let host = hosts.host(object)?;
            *host.public.first().or_else(|| host.addresses.first())?
        }
    };
    Some(Supply::Host(ip_host(address)))
}

fn served(Connectivity { placement, state, .. }: &Connectivity<'_>, object: &Address) -> Option<ServedObject> {
    let home = state.services.home(object).map(|(instance, _)| instance);
    let instances = placement.resources.instances.iter().filter(|instance| home.is_none_or(|home| home == instance.name()));
    let placed = instances.flat_map(|instance| instance.shares.iter().map(move |share| (instance, share))).find(|(_, share)| share.owner == *object);
    placed.map_or_else(|| recorded(state, object), |(instance, share)| ServedObject::new(instance.name(), share, state))
}

fn supplied(connectivity: &Connectivity<'_>, ServedObject { instance, share, content, has_certificate, .. }: &ServedObject) -> Option<Supply> {
    let instance = connectivity.placement.resources.instances.iter().find(|placed| *placed.name() == instance.0)?;
    let on = |machine: &Id<{ Kind::Machine }>| {
        let server = connectivity.state.services.member(instance.name(), Some(machine.name())).ok()?;
        let is_settled = [server.member.has_certificate, connectivity.certificate(instance, machine).is_some()] == [*has_certificate; 2];
        connectivity.lending(instance, machine).filter(|_| is_settled)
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
    Some(Supply::Service(LentService { kind: instance.category, name: name.clone(), writer, standbys, is_hosted }))
}

// --- [CONSUMER]

impl Supply {
    pub(crate) const fn server(&self) -> Option<&Server<String, EnvironmentAddress>> {
        match self {
            Self::Service(LentService { writer, .. }) => Some(writer),
            Self::PublicUrl(_) | Self::Host(_) => None,
        }
    }
}
