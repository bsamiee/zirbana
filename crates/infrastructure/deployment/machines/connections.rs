use core::{iter, num::NonZero};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::OptionFuture;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use zirbana::environment::Environment;
use zirbana::machine::{Algorithms, Connection, HostIdentity, Identity, Machine, Reach, ServerConnection};
use zirbana::names::{Host, UserName};
use zirbana::reference::{ComputeTarget, Id, Kind};
use zirbana_accounts::{Lookup, Observation, Refusal};
use zirbana_compute::machines::{self, AddressScope, PowerState};
use zirbana_docker::{Docker, Project};
use zirbana_provisioning::outputs::Exposed;
use zirbana_ssh::authentication::{Auth, private_key, public_key};
use zirbana_ssh::host_keys::{HostKeys, Trust};
use zirbana_ssh::keys::PublicKey;
use zirbana_ssh::{AlgorithmKind, Client, ClientConfig, Destination, SshError};
use zirbana_state::records::Fingerprint;

use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::compute::provider;
use crate::accounts::credentials::{Secret, machine_variable};
use crate::host::Server;
use crate::machines::servers::unsupported;
use crate::operator::Operator;
use crate::state::Identities;
use crate::state::availability::Availability;
use crate::state::work::Rewrite;
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize, Rewrite)]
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

#[derive(derive_more::Debug)]
pub(crate) struct Connections<'environment> {
    #[debug(skip)]
    pub(crate) operator: &'environment Operator<'environment>,
    pub(crate) project: &'environment Project,
    pub(crate) environment: &'environment Environment,
}

#[derive(Debug, thiserror::Error)]
#[error("{on} could not be reached")]
pub(crate) struct Unreached {
    pub on: ComputeTarget,
    pub source: DeploymentError,
}

pub(crate) fn unreached(on: &ComputeTarget, source: DeploymentError) -> DeploymentError { DeploymentError::foreign(source.class(), Unreached { on: on.clone(), source }) }

impl Connections<'_> {
    pub(crate) async fn client(&self, machine: &Machine, state: &Snapshot) -> Result<Client, DeploymentError> {
        let availability = state.availability(machine);
        availability.retains_work().ok_or_else(|| unsupported(machine, format!("it is {availability}")))?;
        self.open(machine, state.into()).await
    }

    pub(crate) async fn docker(&self, machine: &Machine, state: &Snapshot) -> Result<Docker, DeploymentError> { self.operator.engine(&self.client(machine, state).await?) }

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

    // --- [CONNECTIONS]

    pub(crate) async fn open(&self, machine: &Machine, identities: Identities<'_>) -> Result<Client, DeploymentError> { self.connect(machine, None, identities).await }

    pub(super) async fn open_server(&self, machine: &Machine, server: &Observation<machines::Machine>, state: &Snapshot) -> Result<Client, DeploymentError> {
        self.connect(machine, Some(server), state.into()).await
    }

    async fn connect(&self, machine: &Machine, observed: Option<&Observation<machines::Machine>>, identities: Identities<'_>) -> Result<Client, DeploymentError> {
        let name = machine.id.name();
        let resolving = async {
            let read = match observed {
                Some(_) => None,
                None => self.server(machine, identities).await?,
            };
            self.destination(machine, observed.or(read.as_ref()), identities).await
        };
        let opened = self.operator.pool.open(self.identity(machine, identities)?, resolving).await;
        opened.map_err(|error: DeploymentError| match &error {
            DeploymentError::Ssh(failure) if matches!(**failure, SshError::HostKey { .. }) => {
                let basis = match (&machine.connection.host, identities.state.hosts.get(name)) {
                    (Some(_), _) => "`connection.host` states",
                    (None, Some(_)) => "an earlier run recorded, which `connection.host` replaces",
                    (None, None) => "`known_hosts` and this run hold, which `connection.host` replaces",
                };
                error.during(format!("match the host key of `{name}` with what {basis}"))
            }
            _ => error,
        })
    }

    fn identity(&self, machine: &Machine, identities: Identities<'_>) -> Result<Server, DeploymentError> {
        let address = match machine.reach() {
            Reach::Direct(host, login) => Some((host.clone(), login.port)),
            Reach::Created(_) | Reach::Found(_) | Reach::Priced => None,
        };
        let way = iter::successors(Some(machine), |hop| self.declared(hop.connection.jump.as_ref()?, identities.state));
        let meshed = way.map(|hop| match hop.reach() {
            Reach::Created(_) | Reach::Found(_) => identities.state.mesh_address(hop.id.name()),
            Reach::Direct(..) | Reach::Priced => None,
        });
        let user = machine.reach().login().map(|login| login.user);
        let login = Fingerprint::of(&(address, meshed.collect::<Vec<_>>(), user, &machine.origin, &machine.connection, ManagedKey::of(machine, identities.state)))?;
        let held = identities.acquired(&(&machine.id).into(), &machine.origin, provider(&machine.capacity))?;
        Ok(Server { project: self.project.name.clone(), machine: machine.id.name().clone(), supplied: held.map(|held| held.identity), login })
    }

    async fn destination(&self, machine: &Machine, server: Option<&Observation<machines::Machine>>, identities: Identities<'_>) -> Result<Destination, DeploymentError> {
        let (host, login) = match (machine.reach(), server) {
            (Reach::Direct(host, login), _) => (host.clone(), login),
            (Reach::Created(login) | Reach::Found(login), Some(server)) => (address(machine, server, &login, identities.state)?, login),
            (Reach::Created(_) | Reach::Found(_), None) => return Err(unsupported(machine, "the server is awaiting provisioning")),
            (Reach::Priced, _) => return Err(unsupported(machine, format!("{} has no SSH transport", machine.capacity))),
        };
        let config = self.config(machine, (&host, login), server, identities.state).await?;
        let jump = OptionFuture::from(machine.connection.jump.as_ref().map(|jump| Box::pin(self.open_jump(jump, identities)))).await.transpose()?;
        Ok(Destination { config, jump })
    }

    pub(crate) fn declared<'known>(&'known self, machine: &Id<{ Kind::Machine }>, state: &'known Snapshot) -> Option<&'known Machine> {
        let applied = state.declared.iter().flat_map(|environment| &environment.machines);
        iter::chain(&self.environment.machines, applied).find(|declared| declared.id == *machine)
    }

    async fn open_jump(&self, jump: &Id<{ Kind::Machine }>, identities: Identities<'_>) -> Result<Client, DeploymentError> {
        let machine = self.declared(jump, identities.state).ok_or_else(|| DeploymentError::Unplanned { name: jump.name().clone() })?;
        let opened = match identities.state.availability(machine) {
            down @ (Availability::Off { .. } | Availability::Lost { .. }) => Err(unsupported(machine, format!("it is {down}"))),
            Availability::Absent | Availability::Ordered { .. } | Availability::Active | Availability::Cordoned { .. } => self.open(machine, identities).await,
        };
        opened.map_err(|error| error.at(&machine.id))
    }

    async fn config(&self, machine: &Machine, (host, login): (&Host, ServerConnection), server: Option<&Observation<machines::Machine>>, state: &Snapshot) -> Result<ClientConfig, DeploymentError> {
        let auth = self.login(machine, state).await?;
        let user = match (ManagedKey::of(machine, state), server) {
            (Some(managed), _) => managed.user.clone(),
            (None, None) => login.user,
            (None, Some(server)) => {
                let account = self.accounts(machine).await?.compute(&machine.capacity, None).await?;
                let user = account.compute().user(server, &auth.public_key().to_string()).await?;
                user.map(|user| user.parse::<UserName>()).transpose()?.unwrap_or(login.user)
            }
        };
        let Connection { timeout, keepalive, unanswered, sessions, algorithms, .. } = &machine.connection;
        let config = ClientConfig {
            host: host.as_ref().into(),
            port: login.port,
            user: user.as_ref().into(),
            auth,
            trust: self.trust(machine, (host, login.port), state).await?,
            timeout: (*timeout).into(),
            keepalive: Some((*keepalive).into()),
            unanswered: (*unanswered).into(),
            ..
        };
        let config = ClientConfig { max_sessions: sessions.map_or(config.max_sessions, Into::into), ..config };
        prefer(config, algorithms).map_err(|error| DeploymentError::from(error).during(format!("read `connection.algorithms` of `{}`", machine.id.name())))
    }

    // --- [HOST_KEYS]

    fn known_hosts(&self) -> [PathBuf; 2] { [self.operator.host.home.join(".ssh/known_hosts"), "/etc/ssh/ssh_known_hosts".into()] }

    async fn trust(&self, machine: &Machine, (host, port): (&Host, NonZero<u16>), state: &Snapshot) -> Result<Trust, DeploymentError> {
        let host = Arc::<str>::from(host.as_ref());
        let revoked = HostKeys::read_revoked(self.known_hosts(), host.clone(), port).await?;
        let recorded = state.hosts.get(machine.id.name()).map(|key| public_key(key)).transpose()?;
        let known = HostKeys::read(self.known_hosts(), host, port);
        Ok(match (&machine.connection.host, recorded, machine.reach()) {
            (Some(HostIdentity::Key(key)), ..) => Trust::Keys(HostKeys { keys: vec![public_key(key.as_ref())?], revoked, .. }),
            (Some(HostIdentity::Authority(key)), ..) => Trust::Keys(HostKeys { authorities: vec![public_key(key.as_ref())?], revoked, .. }),
            (None, Some(key), _) if is_among(&revoked, &key) => Trust::Keys(known.await?),
            (None, Some(key), _) => Trust::Keys(HostKeys { keys: vec![key], revoked, .. }),
            (None, None, Reach::Created(_)) => Trust::FirstUse { revoked },
            (None, None, Reach::Direct(..) | Reach::Found(_) | Reach::Priced) => known.await?.or_first_use(),
        })
    }

    pub(crate) async fn enroll(&self, claim: &Claim, machine: &Machine, state: &Snapshot, connection: &Client) -> Result<String, DeploymentError> {
        let host_key = self.enrolled(machine, state, connection).await?;
        if state.hosts.get(&machine.id) != Some(&host_key) {
            claim.update(|draft| Ok::<_, DeploymentError>(draft.hosts.insert(machine.id.clone(), host_key.clone()))).await?;
        }
        Ok(host_key)
    }

    pub(crate) async fn enrolled(&self, machine: &Machine, state: &Snapshot, connection: &Client) -> Result<String, DeploymentError> {
        let presented = connection.host_key().to_string();
        let Some(recorded) = state.hosts.get(machine.id.name()).filter(|recorded| machine.connection.host.is_none() && **recorded != presented) else { return Ok(presented) };
        let revoked = HostKeys::read_revoked(self.known_hosts(), connection.host().into(), connection.port()).await?;
        is_among(&revoked, &public_key(recorded)?).then_some(presented).ok_or_else(|| unsupported(machine, "SSH host identity changed after planning"))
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
            Some(Identity::Agent { key, socket }) => {
                let key = key.as_ref().map(|key| public_key(key.as_ref())).transpose()?;
                Auth::agent(socket.as_deref().map(Path::new), key.as_ref(), machine.connection.timeout.into()).await.map_err(unusable)
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(crate) const fn connections<'opened>(&'opened self, environment: &'opened Environment) -> Connections<'opened> { Connections { operator: self, project: &self.project, environment } }
}

fn address(machine: &Machine, Observation { identity, observed, .. }: &Observation<machines::Machine>, login: &ServerConnection, state: &Snapshot) -> Result<Host, DeploymentError> {
    (observed.power == PowerState::Running).ok_or_else(|| unsupported(machine, format!("server {} is {}", identity.id, observed.state)))?;
    let scope = scope(login);
    let address = match (observed.address(scope), scope) {
        (None, Some(AddressScope::Private) | None) => state.mesh_address(machine.id.name()),
        (address, _) => address,
    };
    let unaddressed = || {
        let family = scope.map_or_else(String::new, |scope| format!("{scope} "));
        let source = io::Error::new(io::ErrorKind::AddrNotAvailable, format!("neither its provider nor its mesh lists a {family}address for it"));
        SshError::Unreached { host: identity.id.clone(), port: login.port, source }
    };
    Ok(address.ok_or_else(unaddressed)?.to_string().parse()?)
}

pub(super) fn scope(login: &ServerConnection) -> Option<AddressScope> { login.private.map(|is_private| if is_private { AddressScope::Private } else { AddressScope::Public }) }

pub(crate) fn enrolled_user(state: &Snapshot, machine: &Machine) -> Option<UserName> {
    ManagedKey::of(machine, state).map(|key| key.user.clone()).or_else(|| machine.reach().login().map(|login| login.user))
}

fn is_among(revoked: &[PublicKey], key: &PublicKey) -> bool { revoked.iter().any(|revoked| revoked.key_data() == key.key_data()) }

fn prefer(options: ClientConfig, Algorithms { key_exchange, host_key, cipher, mac, compression }: &Algorithms) -> Result<ClientConfig, SshError> {
    let options = options.prefer(&AlgorithmKind::Kex, key_exchange)?.prefer(&AlgorithmKind::Key, host_key)?;
    options.prefer(&AlgorithmKind::Cipher, cipher)?.prefer(&AlgorithmKind::Mac, mac)?.prefer(&AlgorithmKind::Compression, compression)
}
