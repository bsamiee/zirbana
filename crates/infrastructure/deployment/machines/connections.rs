use core::num::NonZero;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, nonpoison::Mutex};

use futures::future::OptionFuture;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use tokio::sync::OnceCell;
use zirbana::environment::Environment;
use zirbana::machine::{Algorithms, Connection, HostIdentity, Identity, Machine, Reach, ServerConnection};
use zirbana::names::{Host, Name, UserName};
use zirbana::reference::{Address, Id, Kind};
use zirbana_accounts::{Lookup, Observation, Refusal};
use zirbana_compute::machines::{self, AddressScope, PowerState};
use zirbana_docker::{Docker, Project};
use zirbana_provisioning::outputs::Exposed;
use zirbana_ssh::authentication::{Auth, private_key, public_key};
use zirbana_ssh::host_keys::{HostKeys, Trust};
use zirbana_ssh::{AlgorithmKind, Client, ClientConfig, ConnectionGroup, SshError};
use zirbana_state::records::Fingerprint;

use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::compute::provider;
use crate::accounts::credentials::{Secret, machine_variable};
use crate::accounts::suppliers::Identities;
use crate::machines::servers::unsupported;
use crate::operator::Operator;
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManagedKey {
    identity: Fingerprint,
    pub(crate) user: UserName,
    #[serde_as(serialize_as = "Exposed")]
    pub(crate) secret: SecretString,
}

impl ManagedKey {
    pub(crate) fn new(machine: &Machine, user: UserName, secret: SecretString) -> Result<Self, serde_json::Error> { Ok(Self { identity: Self::identity(machine)?, user, secret }) }

    fn of<'state>(machine: &Machine, state: &'state Snapshot) -> Option<&'state Self> { state.ssh_keys.get(machine.id.name()).filter(|key| key.accepts(machine)) }

    pub(crate) fn accepts(&self, machine: &Machine) -> bool { Self::identity(machine).is_ok_and(|identity| identity == self.identity) }

    fn identity(machine: &Machine) -> Result<Fingerprint, serde_json::Error> { Fingerprint::of(&(&machine.connection.identity, machine.reach().login().map(|login| login.user))) }
}

impl PartialEq for ManagedKey {
    fn eq(&self, other: &Self) -> bool { self.identity == other.identity && self.user == other.user && self.secret.expose_secret() == other.secret.expose_secret() }
}

struct Endpoint {
    host: Host,
    port: NonZero<u16>,
    user: UserName,
    auth: Auth,
}

#[derive(Debug, Default)]
struct Session {
    trust: Option<Trust>,
    opening: Arc<OnceCell<Result<Client, Arc<DeploymentError>>>>,
}

impl From<Client> for Session {
    fn from(client: Client) -> Self { Self { trust: None, opening: Arc::new(OnceCell::new_with(Some(Ok(client)))) } }
}

impl Session {
    fn renew(&mut self, is_current: impl Fn(&Client) -> bool) -> (Option<Trust>, Arc<OnceCell<Result<Client, Arc<DeploymentError>>>>) {
        match self.opening.get() {
            Some(Ok(client)) if client.is_closed() || !is_current(client) => *self = Self { trust: Some(Trust::Recorded(client.host_key().clone())), opening: Arc::default() },
            Some(Err(_)) => self.opening = Arc::default(),
            Some(Ok(_)) | None => (),
        }
        (self.trust.clone(), Arc::clone(&self.opening))
    }
}

#[derive(derive_more::Debug)]
pub(crate) struct Connections<'environment> {
    #[debug(skip)]
    pub(crate) operator: &'environment Operator<'environment>,
    pub(crate) project: &'environment Project,
    pub(crate) environment: &'environment Environment,
    group: ConnectionGroup,
    jumps: BTreeMap<&'environment Id<{ Kind::Machine }>, Mutex<Session>>,
}

impl Connections<'_> {
    pub(crate) fn resuming(self, opened: impl Fn(&Name) -> Option<Client>) -> Self {
        let jumps = self.jumps.into_iter().map(|(id, session)| (id, opened(id.name()).map_or(session, |client| Mutex::new(client.into())))).collect();
        Self { jumps, ..self }
    }

    pub(crate) async fn client(&self, machine: &Machine, state: &Snapshot) -> Result<Client, DeploymentError> { self.open(machine, state.into()).await }

    pub(crate) async fn docker(&self, machine: &Machine, state: &Snapshot) -> Result<Docker, DeploymentError> { Ok(Docker::connect(zirbana_docker::Host::from(&self.client(machine, state).await?))?) }

    // --- [SUPPLIERS]

    pub(crate) async fn accounts(&self, machine: &Machine) -> Result<&Accounts, DeploymentError> {
        match Secret::of_capacity(&machine.capacity, None) {
            Some(_) => self.operator.supplier_accounts().await,
            None => Ok(&self.operator.accounts),
        }
    }

    pub(crate) async fn server(&self, machine: &Machine, identities: Identities<'_>) -> Result<Option<Observation<machines::Machine>>, DeploymentError> {
        let held = identities.acquired(&(&machine.id).into(), &machine.origin, provider(&machine.capacity))?;
        let Some(id) = held.as_ref().map(|held| held.identity.id.as_str()).or(machine.origin.id()) else { return Ok(None) };
        let account = self.accounts(machine).await?.compute(&machine.capacity, None).await?;
        let machines = account.machines();
        let server = match &held {
            Some(held) => machines.require(held).await?,
            None => machines.read(Lookup::Id(id)).await?.ok_or_else(|| machines.provider().refuse(id, Refusal::Absent))?,
        };
        Ok(Some(server))
    }

    // --- [SESSIONS]

    pub(crate) async fn open(&self, machine: &Machine, identities: Identities<'_>) -> Result<Client, DeploymentError> {
        let server = self.server(machine, identities).await?;
        self.open_at(machine, server.as_ref(), identities).await
    }

    pub(super) async fn open_server(&self, machine: &Machine, server: &Observation<machines::Machine>, state: &Snapshot) -> Result<Client, DeploymentError> {
        self.open_at(machine, Some(server), state.into()).await
    }

    async fn open_at(&self, machine: &Machine, server: Option<&Observation<machines::Machine>>, identities: Identities<'_>) -> Result<Client, DeploymentError> {
        let endpoint = self.endpoint(machine, server, identities.state).await?;
        let is_current = |client: &Client| (client.host(), client.port(), client.user()) == (endpoint.host.as_ref(), endpoint.port, endpoint.user.as_ref());
        self.session(machine, is_current, async |trust| self.connect(machine, &endpoint, trust, identities).await).await
    }

    async fn session(&self, machine: &Machine, is_current: impl Fn(&Client) -> bool, open: impl AsyncFnOnce(Option<Trust>) -> Result<Client, DeploymentError>) -> Result<Client, DeploymentError> {
        let Some(session) = self.jumps.get(&machine.id) else { return open(None).await };
        let (trust, opening) = session.lock().renew(is_current);
        Ok(opening.get_or_init(async || open(trust).await.map_err(Arc::new)).await.clone()?)
    }

    async fn connect(&self, machine: &Machine, Endpoint { host, port, user, auth }: &Endpoint, presented: Option<Trust>, identities: Identities<'_>) -> Result<Client, DeploymentError> {
        let Connection { host: identity, jump, timeout, keepalive, unanswered, sessions, algorithms, .. } = &machine.connection;
        let (trust, basis) = match (identity, presented, identities.state.hosts.get(machine.id.name()), machine.reach()) {
            (Some(HostIdentity::Key(key)), ..) => (Trust::Keys(HostKeys { keys: vec![public_key(key.as_ref())?], .. }), "`connection.host` states"),
            (Some(HostIdentity::Authority(key)), ..) => (Trust::Keys(HostKeys { authorities: vec![public_key(key.as_ref())?], .. }), "`connection.host` states"),
            (None, Some(trust), ..) => (trust, "it presented earlier in this run, which `connection.host` replaces"),
            (None, None, Some(key), _) => (Trust::Recorded(public_key(key)?), "an earlier run recorded, which `connection.host` replaces"),
            (None, None, None, Reach::Created(_)) => (Trust::Created, "`known_hosts` leaves unrevoked"),
            (None, None, None, Reach::Direct(..) | Reach::Found(_) | Reach::Priced) => (Trust::Unknown, "`known_hosts` holds, which `connection.host` replaces"),
        };
        let jump = OptionFuture::from(jump.as_ref().map(|jump| Box::pin(self.through(jump, (host, *port), identities)))).await.transpose()?;
        let options = ClientConfig {
            host: host.as_ref().into(),
            port: *port,
            user: user.as_ref().into(),
            auth: auth.clone(),
            trust,
            known_hosts: self.known_hosts().into(),
            jump,
            timeout: (*timeout).into(),
            keepalive: Some((*keepalive).into()),
            unanswered: (*unanswered).into(),
            ..
        };
        let options = ClientConfig { max_sessions: sessions.map_or(options.max_sessions, Into::into), ..options };
        let options = prefer(options, algorithms).map_err(|error| DeploymentError::from(error).during(format!("read `connection.algorithms` of `{}`", machine.id.name())))?;
        self.group.open(options).await.map_err(|error| match error {
            SshError::HostKey { .. } => DeploymentError::from(error).during(format!("match the host key of `{}` with what {basis}", machine.id.name())),
            error => error.into(),
        })
    }

    async fn through(&self, jump: &Id<{ Kind::Machine }>, (host, port): (&Host, NonZero<u16>), identities: Identities<'_>) -> Result<Client, DeploymentError> {
        let machine = self.environment.machines.iter().find(|machine| machine.id == *jump).ok_or_else(|| DeploymentError::Unplanned { name: jump.name().clone() })?;
        let user: Option<&str> = ManagedKey::of(machine, identities.state).map(|key| key.user.as_ref());
        let is_current = |client: &Client| user.is_none_or(|user| user == client.user());
        let opening = self.session(machine, is_current, async |trust| {
            let server = self.server(machine, identities).await?;
            self.connect(machine, &self.endpoint(machine, server.as_ref(), identities.state).await?, trust, identities).await
        });
        opening.await.map_err(|error| match error {
            DeploymentError::Shared(cause) if matches!(&*cause, DeploymentError::Ssh(failure) if failure.is_retryable()) =>
                SshError::Unreached { host: host.to_string(), port, source: io::Error::other(cause) }.into(),
            error => error.at(Address::from(&machine.id)),
        })
    }

    async fn endpoint(&self, machine: &Machine, server: Option<&Observation<machines::Machine>>, state: &Snapshot) -> Result<Endpoint, DeploymentError> {
        let auth = self.login(machine, state).await?;
        let managed = ManagedKey::of(machine, state).map(|key| key.user.clone());
        match (machine.reach(), server) {
            (Reach::Direct(host, login), _) => Ok(Endpoint { host: host.clone(), port: login.port, user: managed.unwrap_or(login.user), auth }),
            (Reach::Created(login) | Reach::Found(login), Some(server)) => {
                let host = address(machine, server, &login)?;
                let user = match managed {
                    Some(user) => user,
                    None => {
                        let account = self.accounts(machine).await?.compute(&machine.capacity, None).await?;
                        let user = account.compute().user(server, &auth.public_key().to_string()).await?;
                        user.map(|user| user.parse::<UserName>()).transpose()?.unwrap_or(login.user)
                    }
                };
                Ok(Endpoint { host, port: login.port, user, auth })
            }
            (Reach::Created(_) | Reach::Found(_), None) => Err(unsupported(machine, "the server is awaiting provisioning")),
            (Reach::Priced, _) => Err(unsupported(machine, format!("{} has no SSH transport", machine.capacity))),
        }
    }

    // --- [HOST_KEYS]

    fn known_hosts(&self) -> [PathBuf; 2] { [self.operator.host.home.join(".ssh/known_hosts"), "/etc/ssh/ssh_known_hosts".into()] }

    pub(crate) async fn enroll(&self, claim: &Claim, machine: &Machine, state: &Snapshot, connection: &Client) -> Result<String, DeploymentError> {
        let (name, host_key) = (machine.id.name(), self.enrolled(machine, state, connection).await?);
        if state.hosts.get(name) != Some(&host_key) {
            claim.update(|draft| Ok::<_, DeploymentError>(draft.hosts.insert(name.clone(), host_key.clone()))).await?;
        }
        Ok(host_key)
    }

    pub(crate) async fn enrolled(&self, machine: &Machine, state: &Snapshot, connection: &Client) -> Result<String, DeploymentError> {
        let presented = connection.host_key().to_string();
        let Some(recorded) = state.hosts.get(machine.id.name()).filter(|recorded| machine.connection.host.is_none() && **recorded != presented) else { return Ok(presented) };
        let known = HostKeys::read(self.known_hosts(), connection.host().into(), connection.port()).await?;
        known.revokes(public_key(recorded)?.key_data()).then_some(presented).ok_or_else(|| unsupported(machine, "SSH host identity changed after planning"))
    }

    // --- [AUTHENTICATION]

    pub(super) async fn public_key(&self, machine: &Machine, state: &Snapshot) -> Result<String, DeploymentError> { Ok(self.login(machine, state).await?.public_key().to_string()) }

    async fn login(&self, machine: &Machine, state: &Snapshot) -> Result<Auth, DeploymentError> {
        let managed = ManagedKey::of(machine, state);
        let private = async || {
            let secret = match managed {
                Some(key) => &key.secret,
                None => {
                    let name = machine_variable(&machine.id);
                    self.operator.supplier_accounts().await?.credentials.names.get(name.as_ref()).ok_or_else(|| unsupported(machine, format!("{name} is unavailable")))?
                }
            };
            Ok::<_, DeploymentError>(private_key(secret, None)?)
        };
        let unusable = |error: SshError| DeploymentError::from(error).during(format!("sign in to `{}` with its `connection.identity`", machine.id.name()));
        match machine.connection.identity.as_ref().filter(|_| managed.is_none()) {
            None => Ok(private().await?.into()),
            Some(Identity::Certificate { certificate }) => Auth::certificate(private().await?, certificate.as_ref()).map_err(unusable),
            Some(Identity::Agent { key, socket }) => Auth::agent(socket.as_deref().map(Path::new), key.as_ref().map(AsRef::as_ref), machine.connection.timeout.into()).await.map_err(unusable),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(crate) fn connections<'opened>(&'opened self, environment: &'opened Environment) -> Connections<'opened> {
        let jumps = environment.machines.iter().filter_map(|machine| Some((machine.connection.jump.as_ref()?, Mutex::default()))).collect();
        Connections { operator: self, project: &self.project, environment, group: self.group.clone(), jumps }
    }
}

pub(crate) fn enrolled_user(state: &Snapshot, machine: &Machine) -> Option<UserName> {
    ManagedKey::of(machine, state).map(|key| key.user.clone()).or_else(|| machine.reach().login().map(|login| login.user))
}

fn address(machine: &Machine, Observation { identity, observed, .. }: &Observation<machines::Machine>, login: &ServerConnection) -> Result<Host, DeploymentError> {
    (observed.power == PowerState::Running).ok_or_else(|| unsupported(machine, format!("server {} is {}", identity.id, observed.state)))?;
    let scope = login.private.map(|is_private| if is_private { AddressScope::Private } else { AddressScope::Public });
    let unaddressed = || {
        let family = scope.map_or_else(String::new, |scope| format!("{scope} "));
        SshError::Unreached { host: identity.id.clone(), port: login.port, source: io::Error::new(io::ErrorKind::AddrNotAvailable, format!("its provider lists no {family}address for it")) }
    };
    Ok(observed.address(scope).ok_or_else(unaddressed)?.to_string().parse()?)
}

fn prefer(options: ClientConfig, Algorithms { key_exchange, host_key, cipher, mac, compression }: &Algorithms) -> Result<ClientConfig, SshError> {
    let options = options.prefer(&AlgorithmKind::Kex, key_exchange)?.prefer(&AlgorithmKind::Key, host_key)?;
    options.prefer(&AlgorithmKind::Cipher, cipher)?.prefer(&AlgorithmKind::Mac, mac)?.prefer(&AlgorithmKind::Compression, compression)
}
