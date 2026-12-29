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
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::{Mutex, OnceCell};
use tokio::time::timeout;
use zirbana::environment::Environment;
use zirbana::machine::{Algorithms, Capacity, Connection, HostIdentity, Identity, Machine, Reach, ServerConnection, Ssh};
use zirbana::names::{Host, Name, UserName};
use zirbana::reference::{Id, Kind, Segment};
use zirbana_accounts::{Observation, Provider, Recorded, is_same};
use zirbana_compute::machines::{self, PowerState};
use zirbana_docker::Project;
use zirbana_ssh::authentication::{Auth, agent_identities, private_key};
use zirbana_ssh::{Client, ClientConfig, ConnectionGroup, SshError, host_keys::HostKeyPolicy};
use zirbana_state::StateFailure;

use crate::accounts::compute::provider;
use crate::accounts::credentials::{Secret, machine_variable};
use crate::machines::servers::{SCOPE, located, provider_scope, unsupported};
use crate::operator::Operator;
use crate::rotation::ManagedKey;
use crate::state::{ClaimStore, OBJECT, Snapshot};
use crate::suppliers::{Identities, unsupported_by};
use crate::{DeploymentError, accounts::Accounts};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Jump<'environment> {
    machine: &'environment Machine,
    client: Mutex<Option<Client>>,
    attempt: Mutex<Option<Arc<OnceCell<Result<Client, Arc<DeploymentError>>>>>>,
}

struct Destination<'host> {
    host: &'host Host,
    port: NonZero<u16>,
    user: UserName,
    selected: Option<Auth> = None,
}

struct Allocation {
    object: Recorded,
    scope: Option<Value>,
}

impl Allocation {
    fn matches(&self, provider: Provider, object: &Recorded, scope: Option<&Value>) -> bool {
        object.same_resource(provider, &self.object) && (object.scope.is_some() && self.object.scope.is_some() || self.scope.as_ref().zip(scope).is_none_or(|(left, right)| left == right))
    }
}

pub(crate) struct Peer {
    environment: Name,
    hosts: BTreeMap<Name, String>,
    allocations: BTreeMap<Name, Allocation>,
    users: BTreeMap<Name, UserName>,
    replacements: BTreeMap<Name, UserName>,
    claimed: bool,
}

#[derive(derive_more::Debug)]
pub(crate) struct Connections<'environment> {
    #[debug(skip)]
    pub(crate) operator: &'environment Operator<'environment>,
    pub(crate) project: &'environment Project,
    pub(crate) environment: &'environment Environment,
    group: ConnectionGroup,
    jumps: BTreeMap<&'environment Id<{ Kind::Machine }>, Jump<'environment>>,
}

impl<'environment> Connections<'environment> {
    pub(crate) fn new(operator: &'environment Operator<'environment>, environment: &'environment Environment, group: ConnectionGroup) -> Self {
        let machines = &environment.machines;
        let jumps = machines.iter().filter_map(|machine| machine.connection.jump.as_ref()).filter_map(|jump| machines.iter().find(|machine| machine.id == *jump));
        let jumps = jumps.map(|machine| (&machine.id, Jump { machine, client: Mutex::default(), attempt: Mutex::default() })).collect();
        Self { operator, project: &operator.project, environment, group, jumps }
    }

    pub(crate) fn resuming(self, opened: impl Fn(&Name) -> Option<Client>) -> Self {
        let jumps = self.jumps.into_iter().map(|(id, jump)| (id, Jump { client: Mutex::new(opened(id.name())), ..jump })).collect();
        Self { jumps, ..self }
    }

    // --- [SHARED_HOSTS]

    pub(crate) async fn peers(&self, store: &ClaimStore) -> Result<Vec<Peer>, StateFailure> {
        let previews = store.previews();
        let (others, temporary) = futures::future::join(store.environments(), previews.environments()).await;
        let index = crate::delivery::preview::index();
        let others = others?.into_iter().filter(|name| name != self.environment.id.name()).map(|name| (store, self.operator.document.environment(&name), name));
        let temporary = temporary?.into_iter().filter(|name| name != &index).map(|name| (&previews, None, name));
        stream::iter(others.chain(temporary))
            .map(async |(partition, current, peer)| {
                let inspected = partition.inspect(&peer).await?;
                let state = inspected.snapshot.unwrap_or_default();
                let allocations = allocations(&state)?;
                let users = match state.declared.as_deref() {
                    Some(named) => named.machines.iter().filter_map(|machine| Some((machine.id.name().clone(), enrolled_user(&state, machine)?))).collect(),
                    None => state.ssh_keys.iter().map(|(name, key)| (name.clone(), key.user.clone())).collect(),
                };
                let replacements =
                    current.into_iter().flat_map(|named| &named.machines).filter_map(|machine| managed_key(&state, machine).map(|key| (machine.id.name().clone(), key.user.clone()))).collect();
                Ok(Peer { environment: peer, hosts: state.hosts, allocations, users, replacements, claimed: !inspected.holders.is_empty() })
            })
            .buffer_unordered(self.operator.parallel.get())
            .try_collect()
            .await
    }

    pub(crate) async fn exclusive(&self, state: &Snapshot, name: &Name, capacity: &Capacity, object: &Recorded) -> Result<(), DeploymentError> {
        let blocked = |other: &Name, machine: &Name| unsupported_by(name, format!("the same server is in use by machine:{machine} in {other}"));
        let provider = provider(capacity).ok_or_else(|| unsupported_by(name, "the machine has no provider"))?;
        let scope = provider_scope(capacity)?;
        let same = |held: &Allocation| held.matches(provider, object, Some(&scope));
        let own = self.environment.id.name();
        let local = allocations(state)?;
        let host = state.hosts.get(name).filter(|_| local.get(name).is_none_or(same)).map(String::as_str);
        let alias = aliases(&state.hosts, &local, host, same).find(|other| *other != name);
        alias.map_or(Ok(()), |other| Err(blocked(own, other)))?;
        let declared = self.operator.document.environments.iter().find_map(|environment| {
            let machine = environment.machines.iter().find(|machine| identifies(machine, capacity, &object.identity.id) && (environment.id.name() != own || machine.id.name() != name))?;
            Some(blocked(environment.id.name(), machine.id.name()))
        });
        declared.map_or(Ok(()), Err)?;
        let others = self.peers(self.operator.store().await?).await?;
        let shared = others.iter().find_map(|peer| {
            let server = aliases(&peer.hosts, &peer.allocations, host, same).next()?;
            Some(blocked(&peer.environment, server))
        });
        shared.map_or(Ok(()), Err)
    }

    pub(crate) fn shared(&self, state: &Snapshot, peers: Result<&[Peer], &String>, target: &Machine, host: &str, user: Option<&UserName>) -> Option<String> {
        let peers = match peers {
            Ok(peers) => peers,
            Err(error) => return Some(format!("could not read other environments to identify shared hosts: {error}")),
        };
        let supplier = provider(&target.capacity);
        let local = match supplier.map_or_else(|| Ok(BTreeMap::new()), |_| allocations(state)) {
            Ok(local) => local,
            Err(error) => return Some(format!("could not read the recorded servers: {error}")),
        };
        let native = local.get(target.id.name());
        let same = |held: &Allocation| native.zip(supplier).is_some_and(|(allocation, provider)| held.matches(provider, &allocation.object, allocation.scope.as_ref()));
        let matches = |other: Option<&UserName>| user.zip(other).is_none_or(|(user, other)| user == other);
        let enrolled = PublicKey::from_openssh(host).ok();
        let declared = |other: &Machine| {
            same_host(target, native, other)
                || matches!((&other.connection.host, &enrolled), (Some(HostIdentity::Key(key)), Some(identity))
                    if other.reach() != Reach::Priced && PublicKey::from_openssh(key.as_ref()).is_ok_and(|key| key.key_data() == identity.key_data()))
        };
        let deployed = state.declared.as_deref().unwrap_or(self.environment);
        let recorded = aliases(&state.hosts, &local, Some(host), same)
            .filter(|name| *name != target.id.name() && matches(deployed.machines.iter().find(|machine| machine.id.name() == *name).and_then(|machine| enrolled_user(state, machine)).as_ref()));
        let current = self.operator.document.environment(self.environment.id.name());
        let machines = current.into_iter().chain(state.declared.as_deref()).flat_map(|named| &named.machines);
        let stated = machines.filter(|machine| machine.id != target.id && declared(machine) && matches(enrolled_user(state, machine).as_ref())).map(|machine| machine.id.name());
        let local_alias = recorded.chain(stated).next();
        let others = self.operator.document.environments.iter().filter(|named| named.id != self.environment.id);
        let shared = others.filter_map(|named| {
            let enrollment = peers.iter().find(|peer| &peer.environment == named.id.name() && !peer.replacements.is_empty());
            let same_login = |machine: &Machine| match enrollment.and_then(|peer| peer.replacements.get(machine.id.name())) {
                Some(login) => matches(Some(login)),
                None => matches(principal(machine).as_ref()),
            };
            named.machines.iter().any(|machine| declared(machine) && same_login(machine)).then_some(named.id.name())
        });
        let recorded_peers = peers.iter().filter(|peer| aliases(&peer.hosts, &peer.allocations, Some(host), same).any(|name| matches(peer.users.get(name)))).map(|peer| &peer.environment);
        local_alias.map(|name| format!("the same host is also used by machine:{name}")).or_else(|| {
            let environments = shared.chain(recorded_peers).collect::<BTreeSet<_>>();
            let describe = |name: &Name| peers.iter().find(|peer| &peer.environment == name && peer.claimed).map_or_else(|| name.to_string(), |_| format!("{name} (claimed)"));
            (!environments.is_empty()).then(|| format!("it belongs to other environments: {}", environments.into_iter().map(describe).format(", ")))
        })
    }

    // --- [SESSION]

    pub(crate) async fn accounts(&self, machine: &Machine) -> Result<&Accounts, DeploymentError> {
        match Secret::of_capacity(&machine.capacity, None) {
            Some(_) => self.operator.supplier_accounts().await,
            None => Ok(&self.operator.accounts),
        }
    }

    pub(crate) async fn open(&self, machine: &Machine, identities: Identities<'_>) -> Result<Client, DeploymentError> {
        match machine.reach() {
            Reach::Direct(host, login) => {
                let user = managed_key(identities.state, machine).map_or(login.user, |key| key.user.clone());
                self.dial(machine, Destination { host, port: login.port, user, .. }, identities).await
            }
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
        let (user, selected) = match managed_key(identities.state, machine) {
            Some(managed) => (managed.user.clone(), None),
            None => {
                let account = self.accounts(machine).await?.compute(&machine.capacity, None).await?;
                let auth = self.login(machine, identities.state).await?;
                let user = account.compute().user(instance, &openssh(machine, &auth.public_key())?).await?.map(|user| user.parse::<UserName>()).transpose()?;
                (user.unwrap_or(policy.user), Some(auth))
            }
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
        self.dial(machine, Destination { host: &host, port: policy.port, user, selected }, identities).await
    }

    async fn dial(&self, machine: &Machine, target: Destination<'_>, identities: Identities<'_>) -> Result<Client, DeploymentError> {
        match self.jumps.get(&machine.id) {
            None => self.connect(machine, target, None, identities).await,
            Some(Jump { client, .. }) => {
                let mut held = client.lock().await;
                let stated = (target.host.as_ref(), target.port, target.user.as_ref());
                match held.as_ref().filter(|open| !open.is_closed() && (open.host(), open.port(), open.user()) == stated) {
                    Some(open) => Ok(open.clone()),
                    None => {
                        let presented = held.as_ref().map(|closed| closed.host_key().clone());
                        Ok(held.insert(self.connect(machine, target, presented, identities).await?).clone())
                    }
                }
            }
        }
    }

    async fn connect(
        &self,
        machine: &Machine,
        Destination { host, port, user, selected }: Destination<'_>,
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
        let known = self.known(stated.clone(), host.as_ref(), port).await?;
        let withdrawn = iter::chain(&stated.keys, &stated.authorities).find(|key| known.revokes(key.key_data()));
        let basis = withdrawn.map_or(basis, |_| "`known_hosts` holds, as it revokes the key trusted until now");
        let trusted = match identity {
            None if withdrawn.is_some() || stated.accepts_new && !matches!(machine.reach(), Reach::Created(_)) => known,
            _ => HostKeyPolicy { revoked: known.revoked, ..stated },
        };
        let auth = match selected {
            Some(auth) => auth,
            None => self.login(machine, identities.state).await?,
        };
        let opened = ClientConfig::new(host.as_ref().into(), port, user.as_ref().into(), auth, trusted);
        let options = ClientConfig {
            timeout: Some((*timeout).into()),
            keepalive: Some(((*keepalive).into(), (*unanswered).into())),
            max_sessions: sessions.map_or(opened.max_sessions, Into::into),
            preferred: preferred(machine, algorithms)?,
            group: Some(self.group.clone()),
            ..opened
        };
        let jump = OptionFuture::from(jump.as_ref().map(|jump| Box::pin(self.through(jump, identities)))).await.transpose().map_err(|cause| match &*cause {
            DeploymentError::Ssh(_) => SshError::Unreached { host: host.to_string(), port, source: io::Error::other(cause) }.into(),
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
        let presented = openssh(machine, connection.host_key())?;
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

    // --- [AUTHENTICATION]

    pub(super) async fn public_key(&self, machine: &Machine, state: &Snapshot) -> Result<String, DeploymentError> { openssh(machine, &self.login(machine, state).await?.public_key()) }

    async fn login(&self, machine: &Machine, state: &Snapshot) -> Result<Auth, DeploymentError> {
        let managed = managed_key(state, machine);
        let key = async || {
            let secret = match managed {
                Some(held) => &held.secret,
                None => {
                    let name = machine_variable(&machine.id);
                    self.operator.supplier_accounts().await?.credentials.names.get(name.as_ref()).ok_or_else(|| unsupported(machine, format!("{name} is unavailable")))?
                }
            };
            Ok::<_, DeploymentError>(Arc::new(private_key(secret, None)?))
        };
        match machine.connection.identity.as_ref().filter(|_| managed.is_none()) {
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

// --- [LOGINS]

pub(crate) fn principal(machine: &Machine) -> Option<UserName> {
    match machine.reach() {
        Reach::Direct(_, login) | Reach::Created(login) | Reach::Found(login) => Some(login.user),
        Reach::Priced => None,
    }
}

fn managed_key<'state>(state: &'state Snapshot, machine: &Machine) -> Option<&'state ManagedKey> { state.ssh_keys.get(machine.id.name()).filter(|key| key.accepts(machine)) }

pub(crate) fn enrolled_user(state: &Snapshot, machine: &Machine) -> Option<UserName> { managed_key(state, machine).map(|key| key.user.clone()).or_else(|| principal(machine)) }

// --- [SHARED_HOSTS]

fn same_host(left: &Machine, allocation: Option<&Allocation>, right: &Machine) -> bool {
    match (&left.capacity, &right.capacity) {
        (Capacity::Ssh(first), Capacity::Ssh(second)) => {
            let ip = |ssh: &Ssh| ssh.host.as_ref().parse::<IpAddr>().ok().map(|ip| ip.to_canonical());
            first.port.unwrap_or(Ssh::default_port()) == second.port.unwrap_or(Ssh::default_port()) && (first.host == second.host || ip(first).zip(ip(second)).is_some_and(|(one, two)| one == two))
        }
        _ => allocation.map(|held| held.object.identity.id.as_str()).or_else(|| left.origin.id()).is_some_and(|id| identifies(right, &left.capacity, id)),
    }
}

fn identifies(machine: &Machine, capacity: &Capacity, id: &str) -> bool {
    let scopes = capacity.provider_scope().zip(machine.capacity.provider_scope());
    scopes.zip(provider(capacity)).zip(machine.origin.id()).is_some_and(|(((left, right), provider), other)| {
        left.shares_region(right) && left.location.zone().zip(right.location.zone()).is_none_or(|(one, two)| is_same(provider, one, two)) && is_same(provider, id, other)
    })
}

fn allocations(state: &Snapshot) -> Result<BTreeMap<Name, Allocation>, StateFailure> {
    state
        .records
        .iter()
        .filter_map(|(address, record)| {
            let [Segment::Machine(name)] = address.segments() else { return None };
            let values = &record.outputs()?.values;
            Some(Recorded::deserialize(values.get(OBJECT)?).map(|object| (name.clone(), Allocation { object, scope: values.get(SCOPE).cloned() })))
        })
        .collect::<Result<_, _>>()
        .map_err(StateFailure::from)
}

fn aliases<'names>(
    hosts: &'names BTreeMap<Name, String>,
    allocations: &'names BTreeMap<Name, Allocation>,
    host: Option<&str>,
    same: impl Fn(&Allocation) -> bool,
) -> impl Iterator<Item = &'names Name> {
    let enrolled = hosts.iter().filter_map(move |(name, key)| (Some(key.as_str()) == host).then_some(name));
    let servers = allocations.iter().filter_map(move |(name, held)| same(held).then_some(name));
    enrolled.chain(servers)
}

// --- [SSH]

pub(super) fn login(machine: &Machine) -> Result<ServerConnection, DeploymentError> { machine.server().ok_or_else(|| unsupported(machine, "the provider server has no SSH connection policy")) }

fn public_key(machine: &Machine, text: &str) -> Result<PublicKey, DeploymentError> {
    PublicKey::from_openssh(text).map_err(|error| unsupported(machine, format!("`{text}` is no SSH public key: {error}")))
}

fn openssh(machine: &Machine, key: &PublicKey) -> Result<String, DeploymentError> { key.to_openssh().map_err(|error| unsupported(machine, error.to_string())) }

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
