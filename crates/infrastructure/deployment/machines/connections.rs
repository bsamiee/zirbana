use core::net::IpAddr;
use core::num::NonZero;
use core::{iter, mem};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::sync::{Arc, nonpoison};

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use russh::Preferred;
use russh::keys::agent::AgentIdentity;
use russh::keys::{Certificate, PublicKey};
use secrecy::SecretString;
use tokio::sync::{Mutex, OnceCell};
use tokio::time::timeout;
use zirbana::environment::Environment;
use zirbana::machine::{Algorithms, Connection, HostIdentity, Identity, Machine, Reach, ServerConnection};
use zirbana::names::{Host, Name};
use zirbana::reference::{Id, Kind};
use zirbana_accounts::Observation;
use zirbana_compute::machines::{self, PowerState};
use zirbana_docker::Project;
use zirbana_ssh::authentication::{Auth, agent_identities, private_key};
use zirbana_ssh::host_keys::HostKeyPolicy;
use zirbana_ssh::{Client, ClientConfig, SshError};

use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::credentials::machine_variable;
use crate::machines::servers::{located, unsupported};
use crate::state::Snapshot;
use crate::suppliers::Identities;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub(crate) struct Opened(Arc<nonpoison::Mutex<BTreeMap<usize, Vec<Client>>>>);

impl Opened {
    pub(crate) async fn disconnect(&self) {
        let opened = mem::take(&mut *self.0.lock());
        for clients in opened.into_values().rev() {
            join_all(clients.iter().map(Client::disconnect)).await;
        }
    }
}

#[derive(Debug)]
pub(crate) struct Connections<'environment> {
    home: &'environment Path,
    pub(crate) project: &'environment Project,
    pub(crate) environment: &'environment Environment,
    pub(crate) accounts: &'environment Accounts,
    names: &'environment BTreeMap<String, SecretString>,
    opened: Opened,
    jumps: BTreeMap<&'environment Id<{ Kind::Machine }>, Jump<'environment>>,
}

#[derive(Debug)]
struct Jump<'environment> {
    machine: &'environment Machine,
    client: Mutex<Option<Client>>,
    attempt: Mutex<Option<Arc<OnceCell<Result<Client, Arc<DeploymentError>>>>>>,
}

impl<'environment> Connections<'environment> {
    pub(crate) fn new(
        home: &'environment Path,
        project: &'environment Project,
        environment: &'environment Environment,
        accounts: &'environment Accounts,
        names: &'environment BTreeMap<String, SecretString>,
        opened: Opened,
    ) -> Self {
        let machines = &environment.machines;
        let jumps = machines.iter().filter_map(|machine| machine.connection.jump.as_ref()).filter_map(|jump| machines.iter().find(|machine| machine.id == *jump));
        let jumps = jumps.map(|machine| (&machine.id, Jump { machine, client: Mutex::default(), attempt: Mutex::default() })).collect();
        Self { home, project, environment, accounts, names, opened, jumps }
    }

    pub(crate) fn resuming(self, opened: impl Fn(&Name) -> Option<Client>) -> Self {
        let jumps = self.jumps.into_iter().map(|(id, jump)| (id, Jump { client: Mutex::new(opened(id.name())), ..jump })).collect();
        Self { jumps, ..self }
    }

    pub(crate) fn keep(&self, machine: &Machine, client: &Client) {
        let jumps = iter::successors(machine.connection.jump.as_ref(), |jump| self.jumps.get(*jump)?.machine.connection.jump.as_ref());
        self.opened.0.lock().entry(jumps.count()).or_default().push(client.clone());
    }

    pub(crate) async fn open(&self, machine: &Machine, identities: Identities<'_>) -> Result<Client, DeploymentError> {
        match machine.reach() {
            Reach::Direct(host, login) => self.dial(machine, host, &login, identities).await,
            Reach::Created(_) | Reach::Found(_) | Reach::Priced => {
                let held = identities.acquired(&(&machine.id).into(), &machine.origin)?;
                let id = held.as_ref().map(|held| held.identity.id.as_str()).or(machine.origin.id());
                let instance = located(self.accounts, &machine.capacity, id.ok_or_else(|| unsupported(machine, "the server is awaiting provisioning"))?, held.as_ref()).await?;
                self.open_instance(machine, &instance, identities).await
            }
        }
    }

    pub(crate) async fn open_instance(&self, machine: &Machine, instance: &Observation<machines::Machine>, identities: Identities<'_>) -> Result<Client, DeploymentError> {
        let (reference, observed) = (&instance.identity.id, &instance.observed);
        (observed.power == PowerState::Running).ok_or_else(|| unsupported(machine, format!("server {reference} is {}", observed.state)))?;
        let policy = login(machine)?;
        let family = match policy.private {
            Some(true) => "private ",
            Some(false) => "public ",
            None => "",
        };
        let unaddressed =
            || SshError::Unreached { host: reference.clone(), port: policy.port, source: io::Error::new(io::ErrorKind::AddrNotAvailable, format!("its provider lists no {family}address for it")) };
        let host = address(&policy, observed).ok_or_else(unaddressed)?;
        self.dial(machine, &host.to_string().parse()?, &policy, identities).await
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
        let is_withdrawn = iter::chain(&stated.keys, &stated.authorities).any(|key| is_revoked(&known, key));
        let is_first = stated.accepts_new && !matches!(machine.reach(), Reach::Created(_));
        let basis = if is_withdrawn { "`known_hosts` holds, as it revokes the key trusted until now" } else { basis };
        let trusted = if is_first || is_withdrawn && identity.is_none() { known } else { HostKeyPolicy { revoked: known.revoked, ..stated } };
        let opened = ClientConfig::new(host.as_ref().into(), *port, user.as_ref().into(), self.login(machine).await?, trusted);
        let options = ClientConfig {
            timeout: Some((*timeout).into()),
            keepalive: Some(((*keepalive).into(), (*unanswered).into())),
            max_sessions: sessions.map_or(opened.max_sessions, Into::into),
            preferred: preferred(machine, algorithms)?,
            ..opened
        };
        let jump = OptionFuture::from(jump.as_ref().map(|jump| Box::pin(self.through(jump, identities)))).await.transpose().map_err(|cause| match &*cause {
            DeploymentError::Ssh(_) => SshError::Unreached { host: host.to_string(), port: *port, source: io::Error::other(cause) }.into(),
            _ => DeploymentError::foreign(cause.class(), cause),
        })?;
        let connected = Client::open(ClientConfig { jump, ..options }).await.inspect(|client| self.keep(machine, client));
        connected.map_err(|error| match error {
            SshError::HostKey { .. } => DeploymentError::from(error).during(format!("match the host key of `{}` with what {basis}", machine.id.name())),
            error => error.into(),
        })
    }

    async fn known(&self, stated: HostKeyPolicy, host: &str, port: NonZero<u16>) -> Result<HostKeyPolicy, SshError> {
        stated.with_known_hosts([self.home.join(".ssh/known_hosts"), "/etc/ssh/ssh_known_hosts".into()], host.into(), port).await
    }

    pub(crate) async fn enrolled(&self, machine: &Machine, state: &Snapshot, connection: &Client) -> Result<String, DeploymentError> {
        let presented = connection.host_key().to_openssh().map_err(|error| unsupported(machine, error.to_string()))?;
        match state.hosts.get(machine.id.name()).filter(|recorded| machine.connection.host.is_none() && **recorded != presented) {
            None => Ok(presented),
            Some(recorded) => {
                let known = self.known(HostKeyPolicy::default(), connection.host(), connection.port()).await?;
                is_revoked(&known, &public_key(machine, recorded)?).then_some(presented).ok_or_else(|| unsupported(machine, "SSH host identity changed after planning"))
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

    pub(crate) async fn login(&self, machine: &Machine) -> Result<Auth, DeploymentError> {
        let key = || {
            let name = machine_variable(&machine.id);
            let value = self.names.get(name.as_ref()).ok_or_else(|| unsupported(machine, format!("{name} is unavailable")))?;
            Ok::<_, DeploymentError>(Arc::new(private_key(value, None)?))
        };
        match &machine.connection.identity {
            None => key().map(Auth::Key),
            Some(Identity::Certificate { certificate }) => {
                let certificate = Certificate::from_openssh(certificate.as_ref()).map_err(|error| unsupported(machine, format!("the SSH certificate cannot be read: {error}")))?;
                Ok(Auth::Certificate { key: key()?, certificate: Arc::new(certificate) })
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

pub(crate) fn login_key(login: &Auth) -> Cow<'_, PublicKey> {
    match login {
        Auth::Key(key) | Auth::Certificate { key, .. } => Cow::Borrowed(key.public_key()),
        Auth::Agent { identity, .. } => identity.public_key(),
    }
}

pub(crate) fn login(machine: &Machine) -> Result<ServerConnection, DeploymentError> {
    match machine.reach() {
        Reach::Created(login) | Reach::Found(login) => Ok(login),
        Reach::Direct(..) | Reach::Priced => Err(unsupported(machine, "the provider server has no SSH connection policy")),
    }
}

fn address(policy: &ServerConnection, instance: &machines::Machine) -> Option<IpAddr> {
    let is_link_local = |ip: &IpAddr| match ip {
        IpAddr::V4(ip) => ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_unicast_link_local(),
    };
    let is_routable = |ip: &IpAddr| !(ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() || is_link_local(ip));
    let first = |family: &[IpAddr]| family.iter().map(IpAddr::to_canonical).filter(is_routable).min();
    match policy.private {
        Some(true) => first(&instance.private),
        Some(false) => first(&instance.public),
        None => first(&instance.public).or_else(|| first(&instance.private)),
    }
}

fn is_revoked(known: &HostKeyPolicy, key: &PublicKey) -> bool { known.revoked.iter().any(|revoked| revoked.key_data() == key.key_data()) }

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
