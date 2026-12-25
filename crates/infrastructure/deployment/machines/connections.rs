use core::net::IpAddr;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use itertools::Itertools;
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::AgentClient;
use russh::keys::{Certificate, PublicKey};
use russh::{Preferred, keys};
use secrecy::SecretString;
use tokio::sync::Mutex;
use zirbana::environment::Environment;
use zirbana::machine::{Algorithms, Connection, HostIdentity, Identity, Machine, Reach, ServerConnection};
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana_accounts::Observation;
use zirbana_compute::machines::{self, PowerState};
use zirbana_docker::Project;
use zirbana_ssh::authentication::{Auth, private_key};
use zirbana_ssh::host_keys::HostKeyPolicy;
use zirbana_ssh::{Client, ClientConfig};

use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::credentials::machine_variable;
use crate::machines::servers::{located, unsupported};
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Connections<'environment> {
    home: &'environment Path,
    pub(crate) project: &'environment Project,
    pub(crate) environment: &'environment Environment,
    pub(crate) accounts: &'environment Accounts,
    names: &'environment BTreeMap<String, SecretString>,
    jumps: BTreeMap<&'environment Name, Mutex<Option<Client>>>,
}

impl<'environment> Connections<'environment> {
    pub(crate) fn new(
        home: &'environment Path,
        project: &'environment Project,
        environment: &'environment Environment,
        accounts: &'environment Accounts,
        names: &'environment BTreeMap<String, SecretString>,
    ) -> Self {
        let jumps = environment.machines.iter().filter_map(|machine| Some((machine.connection.jump.as_ref()?.name(), Mutex::new(None)))).collect();
        Self { home, project, environment, accounts, names, jumps }
    }

    pub(crate) async fn open(&self, machine: &Machine, state: &Snapshot) -> Result<Client, DeploymentError> {
        let capacity = &machine.capacity;
        match machine.reach() {
            Reach::Direct(host, login) => self.dial(machine, host, &login, state).await,
            Reach::Created(_) | Reach::Found(_) | Reach::Priced => {
                let recorded = state.held(&(&machine.id).into())?;
                let reference = recorded.as_ref().map(|held| held.identity.id.as_str()).or(machine.origin.id());
                let instance = located(self.accounts, capacity, reference.ok_or_else(|| unsupported(machine, "the server is awaiting provisioning"))?, recorded.as_ref()).await?;
                self.open_instance(machine, &instance, state).await
            }
        }
    }

    pub(crate) async fn open_instance(&self, machine: &Machine, instance: &Observation<machines::Machine>, state: &Snapshot) -> Result<Client, DeploymentError> {
        let (reference, observed) = (&instance.identity.id, &instance.observed);
        (observed.power == PowerState::Running).ok_or_else(|| unsupported(machine, format!("server {reference} is {}", observed.state)))?;
        let policy = login(machine)?;
        let family = match policy.private {
            Some(true) => "private ",
            Some(false) => "public ",
            None => "",
        };
        let host = address(&policy, observed).ok_or_else(|| unsupported(machine, format!("server {reference} has no {family}address")))?;
        self.dial(machine, &host.to_string().parse()?, &policy, state).await
    }

    async fn dial(&self, machine: &Machine, host: &Host, login: &ServerConnection, state: &Snapshot) -> Result<Client, DeploymentError> {
        let opening = async {
            let connect = || self.connect(machine, host, login, state);
            match self.jumps.get(machine.id.name()) {
                Some(shared) => {
                    let mut held = shared.lock().await;
                    match held.as_ref() {
                        Some(client) if !client.is_closed() && client.host() == host.as_ref() && client.port() == login.port && client.user() == login.user.as_ref() =>
                            Ok(client.clone()),
                        _ => connect().await.inspect(|client| *held = Some(client.clone())),
                    }
                }
                None => connect().await,
            }
        };
        tokio::time::timeout(machine.connection.timeout.into(), opening).await.map_err(|source| zirbana_ssh::SshError::Unreached {
            host: host.to_string(),
            port: login.port,
            source: source.into(),
        })?
    }

    async fn connect(&self, machine: &Machine, host: &Host, ServerConnection { user, port, .. }: &ServerConnection, state: &Snapshot) -> Result<Client, DeploymentError> {
        let Connection { host: identity, jump, timeout, keepalive, unanswered, sessions, algorithms, .. } = &machine.connection;
        let trusted = match identity {
            Some(HostIdentity::Key(key)) => HostKeyPolicy::Known(vec![public_key(machine, key.as_ref())?]),
            Some(HostIdentity::Authority(key)) => HostKeyPolicy::CertificateAuthority(vec![public_key(machine, key.as_ref())?]),
            None => match state.hosts.get(machine.id.name()) {
                Some(key) => HostKeyPolicy::Known(vec![public_key(machine, key)?]),
                None => {
                    let files = [self.home.join(".ssh/known_hosts"), "/etc/ssh/ssh_known_hosts".into()];
                    HostKeyPolicy::known_hosts(files, host.as_ref().into(), *port, HostKeyPolicy::AcceptNew).await?
                }
            },
        };
        let jump = match jump {
            Some(jump) => Some(Box::pin(self.through(jump, state)).await?),
            None => None,
        };
        let options = ClientConfig {
            jump,
            timeout: Some((*timeout).into()),
            keepalive: Some(((*keepalive).into(), (*unanswered).into())),
            max_sessions: sessions.map(Into::into),
            preferred: preferred(machine, algorithms)?,
            ..ClientConfig::new(host.as_ref().into(), *port, user.as_ref().into(), self.login(machine).await?, trusted)
        };
        Ok(Client::open(options).await?)
    }

    async fn through(&self, jump: &Id<{ Kind::Machine }>, state: &Snapshot) -> Result<Client, DeploymentError> {
        let machine = self.environment.machines.iter().find(|machine| machine.id == *jump).ok_or_else(|| DeploymentError::Unplaced { environment: jump.name().clone() })?;
        self.open(machine, state).await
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
                let held = held_identities(socket.as_deref()).await.map_err(|error| unsupported(machine, format!("the SSH agent did not list its identities: {error}")))?;
                let matching = held.into_iter().filter(|identity| stated.as_ref().is_none_or(|stated| stated.key_data() == identity.public_key().key_data()));
                let mut matching = matching.sorted_by_key(|identity| matches!(identity, AgentIdentity::PublicKey { .. })).collect::<Vec<_>>();
                let keys = matching.iter().map(|identity| identity.public_key().key_data().clone()).unique().count();
                match keys {
                    1 => Ok(Auth::Agent { socket: socket.as_ref().map(Into::into), identity: Arc::new(matching.swap_remove(0)) }),
                    0 => Err(unsupported(machine, "the SSH agent holds no matching identity")),
                    count => Err(unsupported(machine, format!("the SSH agent holds {count} identities. State the public key of one in `connection.identity`"))),
                }
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn held_identities(socket: Option<&str>) -> Result<Vec<AgentIdentity>, keys::Error> {
    match socket {
        Some(path) => AgentClient::connect_uds(path).await?.request_identities().await,
        None => AgentClient::connect_env().await?.request_identities().await,
    }
}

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

pub(crate) fn address(policy: &ServerConnection, instance: &machines::Machine) -> Option<IpAddr> {
    let first = |family: &[IpAddr]| family.iter().map(IpAddr::to_canonical).filter(routable).min();
    match policy.private {
        Some(true) => first(&instance.private),
        Some(false) => first(&instance.public),
        None => first(&instance.public).or_else(|| first(&instance.private)),
    }
}

const fn routable(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => !ip.is_unspecified() && !ip.is_loopback() && !ip.is_multicast() && !ip.is_link_local(),
        IpAddr::V6(ip) => !ip.is_unspecified() && !ip.is_loopback() && !ip.is_multicast() && !ip.is_unicast_link_local(),
    }
}

pub(crate) fn enrolled(machine: &Machine, state: &Snapshot, connection: &Client) -> Result<String, DeploymentError> {
    let observed = connection.host_key();
    let recorded = state.hosts.get(machine.id.name()).filter(|_| machine.connection.host.is_none()).map(|key| public_key(machine, key)).transpose()?;
    recorded.is_none_or(|expected| expected.key_data() == observed.key_data()).ok_or_else(|| unsupported(machine, "SSH host identity changed after planning"))?;
    observed.to_openssh().map_err(|error| unsupported(machine, error.to_string()))
}

fn public_key(machine: &Machine, text: &str) -> Result<PublicKey, DeploymentError> {
    PublicKey::from_openssh(text).map_err(|error| unsupported(machine, format!("`{text}` is no SSH public key: {error}")))
}

fn preferred(machine: &Machine, Algorithms { key_exchange, host_key, cipher, mac, compression }: &Algorithms) -> Result<Preferred, DeploymentError> {
    fn named<T: Clone>(machine: &Machine, stated: &[impl AsRef<str>], library: Cow<'static, [T]>, read: impl Fn(&str) -> Option<T>) -> Result<Cow<'static, [T]>, DeploymentError> {
        let named = stated.iter().map(|name| read(name.as_ref()).ok_or_else(|| unsupported(machine, format!("no SSH algorithm of its kind is named `{}`", name.as_ref())))).collect::<Result<Vec<_>, _>>()?;
        Ok(if named.is_empty() { library } else { Cow::Owned(named) })
    }
    let library = Preferred::DEFAULT;
    Ok(Preferred {
        kex: named(machine, key_exchange, library.kex, |name| name.try_into().ok())?,
        key: named(machine, host_key, library.key, |name| name.parse().ok())?,
        cipher: named(machine, cipher, library.cipher, |name| name.try_into().ok())?,
        mac: named(machine, mac, library.mac, |name| name.try_into().ok())?,
        compression: named(machine, compression, library.compression, |name| name.try_into().ok())?,
        host_key_certificates: library.host_key_certificates,
    })
}
