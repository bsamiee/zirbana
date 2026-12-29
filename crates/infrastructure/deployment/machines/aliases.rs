use core::{net::IpAddr, num::NonZero};
use std::collections::BTreeSet;

use futures::future::{OptionFuture, join};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use russh::keys::PublicKey;
use zirbana::environment::Environment;
use zirbana::machine::{Capacity, HostIdentity, Machine, Reach};
use zirbana::names::{Host, Name, UserName};
use zirbana::reference::{Address, Segment};
use zirbana_accounts::{ObjectReference, is_same};
use zirbana_provisioning::record::Record;

use crate::DeploymentError;
use crate::accounts::compute::provider;
use crate::accounts::suppliers::unsupported_by;
use crate::errors::both;
use crate::machines::connections::{Connections, enrolled_user};
use crate::machines::servers::Order;
use crate::state::{ClaimStore, OBJECT, Observation, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

struct Native {
    capacity: Capacity,
    id: String,
    object: Option<ObjectReference>,
}

impl Native {
    fn recorded(record: &Record<Address>) -> Result<Option<Self>, DeploymentError> {
        let object = record.outputs().and_then(|outputs| outputs.values.get(OBJECT)).map(serde_path_to_error::deserialize::<_, ObjectReference>).transpose()?;
        let order = object.as_ref().and(record.current.as_ref()).map(Order::recorded).transpose()?.flatten();
        Ok(order.zip(object).map(|(order, object)| Self { capacity: order.capacity, id: object.identity.id.clone(), object: Some(object) }))
    }

    fn is_same(&self, other: &Self) -> bool {
        let scopes = self.capacity.provider_scope().zip(other.capacity.provider_scope());
        scopes.zip(provider(&self.capacity)).is_some_and(|((left, right), provider)| {
            let objects = self.object.as_ref().zip(other.object.as_ref());
            let has_native_scopes = objects.is_some_and(|(one, two)| one.scope.is_some() && two.scope.is_some());
            let shares_zone = left.location.zone().zip(right.location.zone()).is_none_or(|(one, two)| is_same(provider, one, two));
            is_same(provider, &self.id, &other.id) && objects.is_none_or(|(one, two)| one.same_resource(provider, two)) && (has_native_scopes || left.shares_region(right) && shares_zone)
        })
    }
}

enum Identity {
    Address(Either<IpAddr, Host>, NonZero<u16>),
    HostKey(PublicKey),
    Native(Box<Native>),
}

impl Identity {
    fn declared(machine: &Machine) -> impl Iterator<Item = Self> {
        let address = match machine.reach() {
            Reach::Direct(host, login) => Some(Self::Address(host.as_ref().parse::<IpAddr>().map_or_else(|_| Either::Right(host.clone()), |ip| Either::Left(ip.to_canonical())), login.port)),
            Reach::Created(_) | Reach::Found(_) | Reach::Priced => None,
        };
        let key = match &machine.connection.host {
            Some(HostIdentity::Key(key)) => PublicKey::from_openssh(key.as_ref()).ok(),
            Some(HostIdentity::Authority(_)) | None => None,
        };
        let native = machine.origin.id().map(|id| Native { capacity: machine.capacity.clone(), id: id.to_owned(), object: None });
        address.into_iter().chain(key.map(Self::HostKey)).chain(native.map(Box::new).map(Self::Native))
    }

    fn is_same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Address(host, port), Self::Address(name, listening)) => (host, port) == (name, listening),
            (Self::HostKey(key), Self::HostKey(presented)) => key.key_data() == presented.key_data(),
            (Self::Native(native), Self::Native(object)) => native.is_same(object),
            (Self::Address(..) | Self::HostKey(_) | Self::Native(_), _) => false,
        }
    }
}

#[derive(derive_more::Display)]
#[display("machine:{machine} in {environment}{}", if *is_claimed { " (claimed)" } else { "" })]
struct Server {
    environment: Name,
    machine: Name,
    is_claimed: bool,
    users: BTreeSet<UserName>,
    identities: Vec<Identity>,
}

impl Server {
    fn known(environment: &Name, is_claimed: bool, state: &Snapshot, declared: Option<&Environment>) -> Result<Vec<Self>, DeploymentError> {
        let machines = declared.into_iter().chain(state.declared.as_deref()).flat_map(|named| &named.machines).filter(|machine| machine.reach() != Reach::Priced);
        let users = machines.clone().filter_map(|machine| Some((machine.id.name(), enrolled_user(state, machine)?))).into_grouping_map().collect::<BTreeSet<_>>();
        let stated = machines.flat_map(|machine| Identity::declared(machine).map(move |identity| Ok((machine.id.name(), identity))));
        let keys = state.hosts.iter().filter_map(|(name, key)| Some(Ok((name, Identity::HostKey(PublicKey::from_openssh(key).ok()?)))));
        let natives = state.records.iter().filter_map(|(address, record)| match address.segments() {
            [Segment::Machine(name)] => Native::recorded(record).transpose().map(|native| Ok::<_, DeploymentError>((name, Identity::Native(Box::new(native?))))),
            _ => None,
        });
        let known = stated.chain(keys).chain(natives).process_results(|rows| rows.into_grouping_map().collect::<Vec<_>>())?;
        let servers = known.into_iter().map(|(machine, identities)| {
            let replacement = || state.ssh_keys.get(machine).map(|key| key.user.clone()).into_iter().collect();
            let users = users.get(machine).cloned().unwrap_or_else(replacement);
            Self { environment: environment.clone(), machine: machine.clone(), is_claimed, users, identities }
        });
        Ok(servers.collect())
    }
}

pub(crate) struct Aliases {
    own: Vec<Server>,
    others: Vec<Server>,
}

impl Aliases {
    pub(crate) async fn read(connections: &Connections<'_>, state: &Snapshot) -> Result<Self, DeploymentError> {
        let (operator, environment) = (connections.operator, connections.environment);
        let (document, name) = (operator.document, environment.id.name());
        let main = OptionFuture::from(environment.preview.then(|| ClaimStore::declared(document, operator.host, Some(environment)))).await.transpose()?;
        let store = match &main {
            Some(store) => store,
            None => operator.store().await?,
        };
        let previews = store.previews();
        let (stored, temporary) = join(store.environments(), previews.environments()).await;
        let (stored, temporary) = both(stored.map_err(DeploymentError::from), temporary.map_err(DeploymentError::from))?;
        let named = document.environments.iter().map(|named| named.id.name().clone()).chain(stored).filter(|other| other != name).unique();
        let named = named.map(|other| (store, document.environment(&other), other));
        let temporary = temporary.into_iter().map(|other| (&previews, None, other));
        let reading = stream::iter(named.chain(temporary)).map(async |(partition, declared, other)| {
            let Observation { snapshot, holders, .. } = partition.inspect(&other).await?;
            Server::known(&other, !holders.is_empty(), &snapshot.unwrap_or_default(), declared)
        });
        let others = reading.buffered(operator.parallel.get()).try_collect::<Vec<_>>().await?;
        let own = Server::known(name, false, state, document.environment(name).or(Some(environment)))?;
        Ok(Self { own, others: others.into_iter().flatten().filter(|server| server.environment != *name).collect() })
    }

    pub(crate) fn sharing(&self, machine: &Name, user: Option<&UserName>) -> Option<String> {
        self.conflict(machine, &self.identities(machine).collect::<Vec<_>>(), |server| user.is_none_or(|login| server.users.is_empty() || server.users.contains(login)))
    }

    pub(crate) fn exclusive(&self, machine: &Name, capacity: &Capacity, object: &ObjectReference) -> Result<(), DeploymentError> {
        let native = Identity::Native(Box::new(Native { capacity: capacity.clone(), id: object.identity.id.clone(), object: Some(object.clone()) }));
        let is_current = self.identities(machine).all(|identity| !matches!(identity, Identity::Native(_)) || identity.is_same(&native));
        let identities = self.identities(machine).filter(|_| is_current).chain([&native]).collect::<Vec<_>>();
        self.conflict(machine, &identities, |_| true).map_or(Ok(()), |reason| Err(unsupported_by(machine, reason)))
    }

    fn identities(&self, machine: &Name) -> impl Iterator<Item = &Identity> { self.own.iter().filter(move |server| server.machine == *machine).flat_map(|server| &server.identities) }

    fn conflict(&self, machine: &Name, identities: &[&Identity], concerns: impl Fn(&Server) -> bool) -> Option<String> {
        let is_alias = |server: &&Server| concerns(server) && server.identities.iter().cartesian_product(identities).any(|(known, identity)| known.is_same(identity));
        let servers = self.own.iter().filter(|server| server.machine != *machine).chain(&self.others);
        let aliases = servers.filter(is_alias).map(ToString::to_string).collect::<BTreeSet<_>>();
        (!aliases.is_empty()).then(|| format!("the same server is also in use by {}", aliases.iter().format(", ")))
    }
}
