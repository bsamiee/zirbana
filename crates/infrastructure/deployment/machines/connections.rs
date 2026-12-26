use core::{iter, net::IpAddr, num::NonZero};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
    sync::Arc,
};

use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use itertools::Itertools;
use russh::keys::{Certificate, PublicKey};
use russh::{Preferred, keys::agent::AgentIdentity};
use secrecy::SecretString;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::{Mutex, OnceCell};
use tokio::time::timeout;
use zirbana::environment::Environment;
use zirbana::machine::{Algorithms, Capacity, Connection, HostIdentity, Identity, Machine, Reach, ServerConnection};
use zirbana::names::{Host, Name, UserName};
use zirbana::reference::{Id, Kind, Segment};
use zirbana_accounts::{Observation, Recorded, is_same};
use zirbana_compute::machines::{self, PowerState};
use zirbana_docker::Project;
use zirbana_ssh::authentication::{Auth, agent_identities, private_key};
use zirbana_ssh::{Client, ClientConfig, ConnectionGroup, SshError, host_keys::HostKeyPolicy};
use zirbana_state::StateFailure;

use crate::accounts::compute::provider;
use crate::accounts::credentials::Secret;
use crate::machines::servers::{SCOPE, located, provider_scope, unsupported};
use crate::operator::Operator;
use crate::{DeploymentError, accounts::Accounts, accounts::credentials::machine_variable};
use crate::{
    state::{ClaimStore, OBJECT, Snapshot},
    suppliers::{Identities, unsupported_by},
};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Debug)]
pub(crate) struct Connections<'environment> {
    #[debug(skip)]
    pub(crate) operator: &'environment Operator<'environment>,
    pub(crate) project: &'environment Project,
    pub(crate) environment: &'environment Environment,
    group: ConnectionGroup,
    jumps: BTreeMap<&'environment Id<{ Kind::Machine }>, Jump<'environment>>,
}

#[derive(Debug)]
struct Jump<'environment> {
    machine: &'environment Machine,
    client: Mutex<Option<Client>>,
    attempt: Mutex<Option<Arc<OnceCell<Result<Client, Arc<DeploymentError>>>>>>,
}

pub(crate) struct Peer {
    environment: Name,
    hosts: BTreeMap<Name, (String, Option<UserName>)>,
    allocations: BTreeMap<Name, (Recorded, Option<Value>)>,
    claimed: bool,
}

pub(crate) fn principal(machine: &Machine) -> Option<UserName> {
    match machine.reach() {
        Reach::Direct(_, login) | Reach::Created(login) | Reach::Found(login) => Some(login.user),
        Reach::Priced => None,
    }
}

fn same_host(left: &Machine, right: &Machine) -> bool {
    match (left.reach(), right.reach()) {
        (Reach::Direct(first, one), Reach::Direct(second, two)) => first == second && one.port == two.port,
        (Reach::Found(_), Reach::Found(_)) => left.origin.id().is_some_and(|id| identifies(right, &left.capacity, id)),
        _ => false,
    }
}

fn identifies(machine: &Machine, capacity: &Capacity, id: &str) -> bool {
    let scopes = capacity.provider_scope().zip(machine.capacity.provider_scope());
    scopes.zip(provider(capacity)).zip(machine.origin.id()).is_some_and(|(((left, right), provider), other)| {
        left.shares_region(right) && left.location.zone().zip(right.location.zone()).is_none_or(|(one, two)| is_same(provider, one, two)) && is_same(provider, id, other)
    })
}

fn allocations(state: &Snapshot) -> Result<BTreeMap<Name, (Recorded, Option<Value>)>, StateFailure> {
    state
        .records
        .iter()
        .filter_map(|(address, record)| {
            let [Segment::Machine(name)] = address.segments() else { return None };
            let values = &record.outputs()?.values;
            Some(Recorded::deserialize(values.get(OBJECT)?).map(|held| (name.clone(), (held, values.get(SCOPE).cloned()))))
        })
        .collect::<Result<_, _>>()
        .map_err(StateFailure::from)
}

pub(crate) async fn peers(store: &ClaimStore, environment: &Name, bound: NonZero<usize>) -> Result<Vec<Peer>, StateFailure> {
    let previews = store.previews();
    let (others, temporary) = futures::future::join(store.environments(), previews.environments()).await;
    let index = crate::delivery::preview::index();
    let others = others?.into_iter().filter(|name| name != environment).map(|name| (store, name));
    let temporary = temporary?.into_iter().filter(|name| name != &index).map(|name| (&previews, name));
    stream::iter(others.chain(temporary))
        .map(async |(partition, peer)| {
            let (state, claims) = partition.inspect(&peer).await?;
            let allocations = state.as_ref().map(allocations).transpose()?.unwrap_or_default();
            let hosts = state.map_or_else(BTreeMap::new, |state| {
                state
                    .hosts
                    .into_iter()
                    .map(|(name, host)| {
                        let machine = state.declared.as_ref().and_then(|named| named.machines.iter().find(|machine| machine.id.name() == &name));
                        let user = state.ssh_keys.get(&name).map(|key| key.user.clone()).or_else(|| machine.and_then(principal));
                        (name, (host, user))
                    })
                    .collect()
            });
            Ok(Peer { environment: peer, hosts, allocations, claimed: !claims.is_empty() })
        })
        .buffer_unordered(bound.get())
        .try_collect()
        .await
}

impl<'environment> Connections<'environment> {
    pub(crate) async fn exclusive(&self, state: &Snapshot, name: &Name, capacity: &Capacity, object: &Recorded) -> Result<(), DeploymentError> {
        let blocked = |other: &Name, machine: &Name| unsupported_by(name, format!("the same server is in use by machine:{machine} in {other}"));
        let provider = provider(capacity).ok_or_else(|| unsupported_by(name, "the machine has no provider"))?;
        let scope = provider_scope(capacity)?;
        let same = |(held, location): &(Recorded, Option<Value>)| {
            object.same_resource(provider, held) && (object.scope.is_some() && held.scope.is_some() || location.as_ref().is_none_or(|known| *known == scope))
        };
        let own = self.environment.id.name();
        let local = allocations(state)?;
        let host = state.hosts.get(name).filter(|_| local.get(name).is_none_or(same));
        let alias = state
            .hosts
            .iter()
            .find(|(other, identity)| *other != name && Some(*identity) == host)
            .map(|(other, _)| other)
            .or_else(|| local.iter().find(|(other, held)| *other != name && same(held)).map(|(other, _)| other));
        alias.map_or(Ok(()), |other| Err(blocked(own, other)))?;
        let declared = self.operator.document.environments.iter().find_map(|environment| {
            let machine = environment.machines.iter().find(|machine| identifies(machine, capacity, &object.identity.id) && (environment.id.name() != own || machine.id.name() != name))?;
            Some(blocked(environment.id.name(), machine.id.name()))
        });
        declared.map_or(Ok(()), Err)?;
        let others = peers(self.operator.store().await?, own, self.operator.parallel).await?;
        let shared = others.iter().find_map(|peer| {
            let server =
                peer.hosts.iter().find(|(_, (identity, _))| Some(identity) == host).map(|(other, _)| other).or_else(|| peer.allocations.iter().find(|(_, held)| same(held)).map(|(other, _)| other))?;
            Some(blocked(&peer.environment, server))
        });
        shared.map_or(Ok(()), Err)
    }

    pub(crate) fn shared(&self, state: &Snapshot, peers: Result<&[Peer], &String>, target: &Machine, host: &str, user: Option<&UserName>) -> Option<String> {
        let matches = |other: Option<&UserName>| user.zip(other).is_none_or(|(user, other)| user == other);
        let alias = state.hosts.iter().find(|(name, identity)| {
            *name != target.id.name() && identity.as_str() == host && matches(self.environment.machines.iter().find(|machine| machine.id.name() == *name).and_then(principal).as_ref())
        });
        if let Some((name, _)) = alias {
            return Some(format!("the same host is also enrolled as machine:{name}"));
        }
        let peers = match peers {
            Ok(peers) => peers,
            Err(error) => return Some(format!("could not read other environments to identify shared hosts: {error}")),
        };
        let declared = self.operator.document.environments.iter().filter(|other| other.id != self.environment.id);
        let shared = declared
            .filter(|other| {
                let enrolled = peers.iter().find(|peer| &peer.environment == other.id.name());
                other.machines.iter().any(|machine| enrolled.is_none_or(|peer| !peer.hosts.contains_key(machine.id.name())) && same_host(target, machine) && matches(principal(machine).as_ref()))
            })
            .map(|other| other.id.name());
        let recorded = peers.iter().filter(|peer| peer.hosts.values().any(|(identity, other)| identity == host && matches(other.as_ref()))).map(|peer| &peer.environment);
        let environments = shared.chain(recorded).collect::<BTreeSet<_>>();
        let describe = |name: &Name| peers.iter().find(|peer| &peer.environment == name && peer.claimed).map_or_else(|| name.to_string(), |_| format!("{name} (claimed)"));
        (!environments.is_empty()).then(|| format!("it belongs to other environments: {}", environments.into_iter().map(describe).format(", ")))
    }

    pub(crate) fn new(operator: &'environment Operator<'environment>, environment: &'environment Environment, group: ConnectionGroup) -> Self {
        let machines = &environment.machines;
        let jumps = machines.iter().filter_map(|machine| machine.connection.jump.as_ref()).filter_map(|jump| machines.iter().find(|machine| machine.id == *jump));
        let jumps = jumps.map(|machine| (&machine.id, Jump { machine, client: Mutex::default(), attempt: Mutex::default() })).collect();
        Self { operator, project: &operator.project, environment, group, jumps }
    }

    pub(crate) async fn accounts(&self, machine: &Machine) -> Result<&Accounts, DeploymentError> {
        match Secret::of_capacity(&machine.capacity, None) {
            Some(_) => self.operator.supplier_accounts().await,
            None => Ok(&self.operator.accounts),
        }
    }

    pub(crate) fn resuming(self, opened: impl Fn(&Name) -> Option<Client>) -> Self {
        let jumps = self.jumps.into_iter().map(|(id, jump)| (id, Jump { client: Mutex::new(opened(id.name())), ..jump })).collect();
        Self { jumps, ..self }
    }

    pub(crate) async fn open(&self, machine: &Machine, identities: Identities<'_>) -> Result<Client, DeploymentError> {
        match machine.reach() {
            Reach::Direct(host, login) => self.dial(machine, host, &login, identities).await,
            Reach::Created(_) | Reach::Found(_) | Reach::Priced => {
                let held = identities.acquired(&(&machine.id).into(), &machine.origin, provider(&machine.capacity))?;
                let id = held.as_ref().map(|held| held.identity.id.as_str()).or(machine.origin.id());
                let id = id.ok_or_else(|| unsupported(machine, "the server is awaiting provisioning"))?;
                let instance = located(self.accounts(machine).await?, &machine.capacity, id, held.as_ref()).await?;
                self.open_instance(machine, &instance, identities).await
            }
        }
    }

    pub(crate) async fn open_instance(&self, machine: &Machine, instance: &Observation<machines::Machine>, identities: Identities<'_>) -> Result<Client, DeploymentError> {
        let (reference, observed) = (&instance.identity.id, &instance.observed);
        (observed.power == PowerState::Running).ok_or_else(|| unsupported(machine, format!("server {reference} is {}", observed.state)))?;
        let policy = login(machine)?;
        let account = self.accounts(machine).await?.compute(&machine.capacity, None).await?;
        let user = match identities.state.ssh_keys.get(machine.id.name()).filter(|key| key.accepts(machine)) {
            Some(managed) => Some(managed.user.clone()),
            None => account.compute().user(instance, &self.public_key(machine, identities.state).await?).await?.map(|user| user.parse::<UserName>()).transpose()?,
        };
        let is_routable = |ip: &IpAddr| {
            let is_link_local = match ip {
                IpAddr::V4(ip) => ip.is_link_local(),
                IpAddr::V6(ip) => ip.is_unicast_link_local(),
            };
            !(is_link_local || ip.is_unspecified() || ip.is_loopback() || ip.is_multicast())
        };
        let first = |family: &[IpAddr]| family.iter().map(IpAddr::to_canonical).filter(is_routable).min();
        let (family, host) = match policy.private {
            Some(true) => ("private ", first(&observed.private)),
            Some(false) => ("public ", first(&observed.public)),
            None => ("", first(&observed.public).or_else(|| first(&observed.private))),
        };
        let unaddressed =
            || SshError::Unreached { host: reference.clone(), port: policy.port, source: io::Error::new(io::ErrorKind::AddrNotAvailable, format!("its provider lists no {family}address for it")) };
        let host = host.ok_or_else(unaddressed)?.to_string().parse::<Host>()?;
        self.dial(machine, &host, &ServerConnection { user: user.unwrap_or(policy.user), ..policy }, identities).await
    }

    async fn dial(&self, machine: &Machine, host: &Host, login: &ServerConnection, identities: Identities<'_>) -> Result<Client, DeploymentError> {
        match self.jumps.get(&machine.id) {
            None => self.connect(machine, (host, login), None, identities).await,
            Some(Jump { client, .. }) => {
                let mut held = client.lock().await;
                let stated = (host.as_ref(), login.port, login.user.as_ref());
                match held.as_ref().filter(|open| !open.is_closed() && (open.host(), open.port(), open.user()) == stated) {
                    Some(open) => Ok(open.clone()),
                    None => {
                        let presented = held.as_ref().map(|closed| closed.host_key().clone());
                        Ok(held.insert(self.connect(machine, (host, login), presented, identities).await?).clone())
                    }
                }
            }
        }
    }

    async fn connect(
        &self,
        machine: &Machine,
        (host, ServerConnection { user, port, .. }): (&Host, &ServerConnection),
        presented: Option<PublicKey>,
        identities: Identities<'_>,
    ) -> Result<Client, DeploymentError> {
        let Connection { host: identity, jump, timeout, keepalive, unanswered, sessions, algorithms, .. } = &machine.connection;
        let (stated, basis) = match (identity, presented, identities.state.hosts.get(machine.id.name())) {
            (Some(HostIdentity::Key(key)), ..) => (HostKeyPolicy { keys: vec![public_key(machine, key.as_ref())?], .. }, "`connection.host` states"),
            (Some(HostIdentity::Authority(key)), ..) => (HostKeyPolicy { authorities: vec![public_key(machine, key.as_ref())?], .. }, "`connection.host` states"),
            (None, Some(key), _) => (HostKeyPolicy { keys: vec![key], .. }, "it presented earlier in this run, which `connection.host` replaces"),
            (None, None, Some(key)) => (HostKeyPolicy { keys: vec![public_key(machine, key)?], .. }, "an earlier run recorded, which `connection.host` replaces"),
            (None, None, None) => (HostKeyPolicy { accepts_new: true, .. }, "`known_hosts` holds, which `connection.host` replaces"),
        };
        let known = self.known(stated.clone(), host.as_ref(), *port).await?;
        let is_withdrawn = iter::chain(&stated.keys, &stated.authorities).any(|key| known.revokes(key.key_data()));
        let is_first = stated.accepts_new && !matches!(machine.reach(), Reach::Created(_));
        let basis = if is_withdrawn { "`known_hosts` holds, as it revokes the key trusted until now" } else { basis };
        let trusted = if is_first || is_withdrawn && identity.is_none() { known } else { HostKeyPolicy { revoked: known.revoked, ..stated } };
        let opened = ClientConfig::new(host.as_ref().into(), *port, user.as_ref().into(), self.login(machine, identities.state).await?, trusted);
        let options = ClientConfig {
            timeout: Some((*timeout).into()),
            keepalive: Some(((*keepalive).into(), (*unanswered).into())),
            max_sessions: sessions.map_or(opened.max_sessions, Into::into),
            preferred: preferred(machine, algorithms)?,
            group: Some(self.group.clone()),
            ..opened
        };
        let jump = OptionFuture::from(jump.as_ref().map(|jump| Box::pin(self.through(jump, identities)))).await.transpose().map_err(|cause| match &*cause {
            DeploymentError::Ssh(_) => SshError::Unreached { host: host.to_string(), port: *port, source: io::Error::other(cause) }.into(),
            _ => DeploymentError::foreign(cause.class(), cause),
        })?;
        Client::open(ClientConfig { jump, ..options }).await.map_err(|error| match error {
            SshError::HostKey { .. } => DeploymentError::from(error).during(format!("match the host key of `{}` with what {basis}", machine.id.name())),
            error => error.into(),
        })
    }

    async fn known(&self, stated: HostKeyPolicy, host: &str, port: NonZero<u16>) -> Result<HostKeyPolicy, SshError> {
        stated.with_known_hosts([self.operator.host.home.join(".ssh/known_hosts"), "/etc/ssh/ssh_known_hosts".into()], host.into(), port).await
    }

    pub(crate) async fn enrolled(&self, machine: &Machine, state: &Snapshot, connection: &Client) -> Result<String, DeploymentError> {
        let presented = connection.host_key().to_openssh().map_err(|error| unsupported(machine, error.to_string()))?;
        match state.hosts.get(machine.id.name()).filter(|recorded| machine.connection.host.is_none() && **recorded != presented) {
            None => Ok(presented),
            Some(recorded) => {
                let known = self.known(HostKeyPolicy::default(), connection.host(), connection.port()).await?;
                known.revokes(public_key(machine, recorded)?.key_data()).then_some(presented).ok_or_else(|| unsupported(machine, "SSH host identity changed after planning"))
            }
        }
    }

    async fn through(&self, jump: &Id<{ Kind::Machine }>, identities: Identities<'_>) -> Result<Client, Arc<DeploymentError>> {
        let Jump { machine, attempt, .. } = self.jumps.get(jump).ok_or_else(|| DeploymentError::Unplanned { name: jump.name().clone() })?;
        let shared = {
            let mut held = attempt.lock().await;
            drop(held.take_if(|earlier| earlier.get().is_some_and(|ended| ended.as_ref().ok().is_none_or(Client::is_closed))));
            held.get_or_insert_default().clone()
        };
        shared.get_or_init(async || self.open(machine, identities).await.map_err(Arc::new)).await.clone()
    }

    pub(crate) async fn public_key(&self, machine: &Machine, state: &Snapshot) -> Result<String, DeploymentError> {
        let login = self.login(machine, state).await?;
        let key = match &login {
            Auth::Key(key) | Auth::Certificate { key, .. } => Cow::Borrowed(key.public_key()),
            Auth::Agent { identity, .. } => identity.public_key(),
        };
        key.to_openssh().map_err(|error| unsupported(machine, error.to_string()))
    }

    pub(crate) async fn key<'held>(&'held self, machine: &Machine, state: &'held Snapshot) -> Result<&'held SecretString, DeploymentError> {
        let name = machine_variable(&machine.id);
        let stored = state.ssh_keys.get(machine.id.name()).filter(|key| key.accepts(machine)).map(|key| &key.secret);
        match stored {
            Some(key) => Ok(key),
            None => self.operator.supplier_accounts().await?.credentials.names.get(name.as_ref()).ok_or_else(|| unsupported(machine, format!("{name} is unavailable"))),
        }
    }

    pub(crate) async fn login(&self, machine: &Machine, state: &Snapshot) -> Result<Auth, DeploymentError> {
        let key = async || Ok::<_, DeploymentError>(Arc::new(private_key(self.key(machine, state).await?, None)?));
        let managed = state.ssh_keys.get(machine.id.name()).is_some_and(|held| held.accepts(machine));
        match machine.connection.identity.as_ref().filter(|_| !managed) {
            None => key().await.map(Auth::Key),
            Some(Identity::Certificate { certificate }) => {
                let certificate = Certificate::from_openssh(certificate.as_ref()).map_err(|error| unsupported(machine, format!("the SSH certificate cannot be read: {error}")))?;
                Ok(Auth::Certificate { key: key().await?, certificate: Arc::new(certificate) })
            }
            Some(Identity::Agent { key: stated, socket }) => {
                let stated = stated.as_ref().map(|text| public_key(machine, text.as_ref())).transpose()?;
                let listing = timeout(machine.connection.timeout.into(), agent_identities(socket.as_deref().map(Path::new))).await;
                let listed = listing.map_err(|elapsed| russh::keys::Error::IO(elapsed.into())).flatten();
                let held = listed.map_err(|error| unsupported(machine, format!("the SSH agent did not list its identities: {error}")))?;
                let matching = held.into_iter().filter(|identity| stated.as_ref().is_none_or(|stated| stated.key_data() == identity.public_key().key_data()));
                let certified = matching.sorted_by_key(|identity| matches!(identity, AgentIdentity::PublicKey { .. })).unique_by(|identity| identity.public_key().key_data().clone());
                let identity = certified.exactly_one().map_err(|found| match found.count() {
                    0 => unsupported(machine, "the SSH agent holds no matching identity"),
                    count => unsupported(machine, format!("the SSH agent holds {count} identities. State the public key of one in `connection.identity`")),
                })?;
                Ok(Auth::Agent { socket: socket.as_ref().map(Into::into), identity: Arc::new(identity) })
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn login(machine: &Machine) -> Result<ServerConnection, DeploymentError> {
    match machine.reach() {
        Reach::Created(login) | Reach::Found(login) => Ok(login),
        Reach::Direct(..) | Reach::Priced => Err(unsupported(machine, "the provider server has no SSH connection policy")),
    }
}

fn public_key(machine: &Machine, text: &str) -> Result<PublicKey, DeploymentError> {
    PublicKey::from_openssh(text).map_err(|error| unsupported(machine, format!("`{text}` is no SSH public key: {error}")))
}

fn preferred(machine: &Machine, Algorithms { key_exchange, host_key, cipher, mac, compression }: &Algorithms) -> Result<Preferred, DeploymentError> {
    fn named<T: Clone>(machine: &Machine, stated: &[impl AsRef<str>], library: Cow<'static, [T]>, read: impl Fn(&str) -> Option<T>) -> Result<Cow<'static, [T]>, DeploymentError> {
        match stated {
            [] => Ok(library),
            stated => stated.iter().map(|name| read(name.as_ref()).ok_or_else(|| unsupported(machine, format!("no SSH algorithm of its kind is named `{}`", name.as_ref())))).collect(),
        }
    }
    let library = Preferred::DEFAULT;
    Ok(Preferred {
        kex: named(machine, key_exchange, library.kex, |name| name.try_into().ok())?,
        key: named(machine, host_key, library.key, |name| Preferred::DEFAULT.key.iter().find(|known| known.as_str() == name).cloned())?,
        cipher: named(machine, cipher, library.cipher, |name| name.try_into().ok())?,
        mac: named(machine, mac, library.mac, |name| name.try_into().ok())?,
        compression: named(machine, compression, library.compression, |name| name.try_into().ok())?,
        host_key_certificates: library.host_key_certificates,
    })
}
