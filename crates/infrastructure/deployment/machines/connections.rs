use core::{borrow::Borrow, iter, num::NonZero};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::OptionFuture;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use zirbana::machine::{Algorithms, Capacity, Connection, HostIdentity, Identity, Machine, Reach, ServerConnection};
use zirbana::names::{Host, Name, UserName};
use zirbana::reference::{ComputeTarget, Id, Kind};
use zirbana_accounts::{Observation, Refusal};
use zirbana_compute::machines::{self, AddressScope, PowerState};
use zirbana_docker::ProjectClient;
use zirbana_provisioning::outputs::Exposed;
use zirbana_ssh::authentication::{Auth, private_key, public_key};
use zirbana_ssh::host_keys::HostKeys;
use zirbana_ssh::keys::PublicKey;
use zirbana_ssh::{AlgorithmKind, Client, ClientConfig, SshError};
use zirbana_state::records::Fingerprint;

use crate::DeploymentError;
use crate::accounts::compute::provider;
use crate::accounts::credentials::machine_variable;
use crate::host::{Server, boxed};
use crate::machines::servers::unsupported;
use crate::operator::{Claimed, Context, Operator};
use crate::state::availability::Availability;
use crate::state::work::Rewrite;
use crate::state::{Identities, Snapshot, find_supplied};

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

#[derive(Debug, thiserror::Error)]
#[error("{on} could not be reached")]
pub(crate) struct Unreached {
    pub on: ComputeTarget,
    pub source: DeploymentError,
}

pub(crate) fn unreached(on: &ComputeTarget, source: DeploymentError) -> DeploymentError { DeploymentError::foreign(source.class(), Unreached { on: on.clone(), source }) }

// --- [TARGETS]

struct Target<'run> {
    operator: &'run Operator<'run>,
    machine: &'run Machine,
    identities: Identities<'run>,
    managed: Option<&'run ManagedKey>,
}

impl<'run> Target<'run> {
    fn new(operator: &'run Operator<'run>, machine: &'run Machine, identities: Identities<'run>) -> Self { Self { operator, machine, identities, managed: ManagedKey::of(machine, identities.state) } }

    async fn open(&self, observed: Option<&Observation<machines::Machine>>) -> Result<Client, DeploymentError> {
        let Self { operator, machine, identities, .. } = *self;
        let resolving = async {
            let read = match observed {
                Some(_) => None,
                None => operator.server(machine, identities).await?,
            };
            self.destination(observed.or(read.as_ref())).await
        };
        let opened = operator.run.connections.open(self.identity()?, resolving).await;
        opened.map_err(|error: DeploymentError| match &error {
            DeploymentError::Ssh(failure) if matches!(**failure, SshError::HostKey { .. }) => {
                let name = machine.id.name();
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

    fn identity(&self) -> Result<Server, DeploymentError> {
        let Self { operator, machine, identities, managed } = *self;
        let stated = if let Capacity::Ssh(stated) = &machine.capacity { Some(stated) } else { None };
        let way = iter::successors(Some(machine), |hop| operator.declared_machine(hop.connection.jump.as_ref()?, identities.state));
        let meshed = way.map(|hop| hop.server().and_then(|_| identities.state.mesh_address(hop.id.name()))).collect::<Vec<_>>();
        let login = Fingerprint::of(&(stated, meshed, &machine.origin, &machine.connection, managed))?;
        let held = identities.acquired(&(&machine.id).into(), &machine.origin, provider(&machine.capacity))?;
        Ok(Server { project: operator.project.name.clone(), machine: machine.id.name().clone(), supplied: held.map(|held| held.identity), login })
    }

    async fn destination(&self, server: Option<&Observation<machines::Machine>>) -> Result<ClientConfig, DeploymentError> {
        let (host, login) = match (self.machine.reach(), server) {
            (Reach::Direct(host, login), _) => (host.clone(), login),
            (Reach::Created(login) | Reach::Found(login), Some(server)) => (self.address(server, &login)?, login),
            (Reach::Created(_) | Reach::Found(_), None) => return Err(unsupported(self.machine, "the server is awaiting provisioning")),
            (Reach::Priced, _) => return Err(unsupported(self.machine, format!("{} has no SSH transport", self.machine.capacity))),
        };
        let config = self.config(&host, login, server).await?;
        let jump = OptionFuture::from(self.machine.connection.jump.as_ref().map(|jump| Box::pin(self.open_jump(jump)))).await.transpose()?;
        Ok(ClientConfig { jump, ..config })
    }

    async fn open_jump(&self, jump: &Id<{ Kind::Machine }>) -> Result<Client, DeploymentError> {
        let Self { operator, identities, .. } = *self;
        let machine = operator.declared_machine(jump, identities.state).ok_or_else(|| DeploymentError::Unplanned { name: jump.name().clone() })?;
        let opened = match identities.state.availability(machine) {
            down @ (Availability::Off { .. } | Availability::Lost { .. }) => Err(unsupported(machine, format!("it is {down}"))),
            Availability::Absent | Availability::Ordered { .. } | Availability::Active | Availability::Cordoned { .. } => operator.open(machine, identities).await,
        };
        opened.map_err(|error| error.at(&machine.id))
    }

    fn address(&self, Observation { identity, observed, .. }: &Observation<machines::Machine>, login: &ServerConnection) -> Result<Host, DeploymentError> {
        (observed.power == PowerState::Running).ok_or_else(|| unsupported(self.machine, format!("server {} is {}", identity.id, observed.state)))?;
        let scope = scope(login);
        let address = match (observed.address(scope), scope) {
            (None, Some(AddressScope::Private) | None) => self.identities.state.mesh_address(self.machine.id.name()),
            (address, _) => address,
        };
        let unaddressed = || {
            let family = scope.map_or_else(String::new, |scope| format!("{scope} "));
            let source = io::Error::new(io::ErrorKind::AddrNotAvailable, format!("neither its provider nor its mesh lists a {family}address for it"));
            SshError::Unreached { host: identity.id.clone(), port: login.port, source }
        };
        Ok(address.ok_or_else(unaddressed)?.to_string().parse()?)
    }

    async fn config(&self, host: &Host, login: ServerConnection, server: Option<&Observation<machines::Machine>>) -> Result<ClientConfig, DeploymentError> {
        let auth = self.auth().await?;
        let user = match (self.managed, server) {
            (Some(managed), _) => managed.user.clone(),
            (None, None) => login.user,
            (None, Some(server)) => {
                let account = self.operator.accounts.compute(&self.machine.capacity, None).await?;
                let user = account.compute().user(server, &auth.public_key().to_string()).await?;
                user.map(|user| user.parse::<UserName>()).transpose()?.unwrap_or(login.user)
            }
        };
        let Connection { timeout, keepalive, unanswered, sessions, algorithms, .. } = &self.machine.connection;
        let config = ClientConfig {
            host: host.as_ref().into(),
            port: login.port,
            user: user.as_ref().into(),
            auth,
            trust: self.trust(host.as_ref().into(), login.port).await?,
            timeout: (*timeout).into(),
            keepalive: Some((*keepalive).into()),
            unanswered: (*unanswered).into(),
            ..
        };
        let config = ClientConfig { max_sessions: sessions.map_or(config.max_sessions, Into::into), ..config };
        prefer(config, algorithms).map_err(|error| DeploymentError::from(error).during(format!("read `connection.algorithms` of `{}`", self.machine.id.name())))
    }

    async fn trust(&self, host: Arc<str>, port: NonZero<u16>) -> Result<HostKeys, DeploymentError> {
        let known = HostKeys::read(self.operator.known_hosts(), host, port).await?;
        let recorded = self.identities.state.hosts.get(self.machine.id.name()).map(|key| public_key(key)).transpose()?;
        Ok(match (&self.machine.connection.host, recorded, self.machine.reach()) {
            (Some(HostIdentity::Key(key)), ..) => HostKeys { keys: vec![public_key(key.as_ref())?], revoked: known.revoked, .. },
            (Some(HostIdentity::Authority(key)), ..) => HostKeys { authorities: vec![public_key(key.as_ref())?], revoked: known.revoked, .. },
            (None, Some(key), _) if is_among(&known.revoked, &key) => known,
            (None, Some(key), _) => HostKeys { keys: vec![key], revoked: known.revoked, .. },
            (None, None, Reach::Created(_)) => HostKeys { revoked: known.revoked, accept_new: true, .. },
            (None, None, Reach::Direct(..) | Reach::Found(_) | Reach::Priced) => HostKeys { accept_new: true, ..known },
        })
    }

    async fn auth(&self) -> Result<Auth, DeploymentError> {
        let Self { operator, machine, managed, .. } = *self;
        let private = async || {
            let secret = match managed {
                Some(key) => &key.secret,
                None => {
                    let name = machine_variable(&machine.id);
                    operator.accounts.credentials().await?.names.get(name.as_ref()).ok_or_else(|| unsupported(machine, format!("{name} is unavailable")))?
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

impl Context<'_> {
    pub(crate) fn declared_machine<'known>(&'known self, machine: &(impl Borrow<Name> + ?Sized), state: &'known Snapshot) -> Option<&'known Machine> {
        let environments = self.environment.into_iter().chain(state.declared.as_deref());
        environments.flat_map(|environment| &environment.machines).find(|declared| declared.id.name() == machine.borrow())
    }
}

impl Operator<'_> {
    pub(crate) async fn client(&self, machine: &Machine, state: &Snapshot) -> Result<Client, DeploymentError> {
        let availability = state.availability(machine);
        availability.retains_work().ok_or_else(|| unsupported(machine, format!("it is {availability}")))?;
        self.open(machine, state.into()).await
    }

    pub(crate) async fn docker(&self, machine: &Machine, state: &Snapshot) -> Result<ProjectClient, DeploymentError> { self.engine(&self.client(machine, state).await?) }

    // --- [SUPPLIERS]

    pub(crate) async fn server(&self, machine: &Machine, identities: Identities<'_>) -> Result<Option<Observation<machines::Machine>>, DeploymentError> {
        let held = identities.acquired(&(&machine.id).into(), &machine.origin, provider(&machine.capacity))?;
        let Some(id) = held.as_ref().map(|held| held.identity.id.as_str()).or(machine.origin.id()) else { return Ok(None) };
        let account = self.accounts.compute(&machine.capacity, None).await?;
        let machines = account.machines();
        let server = find_supplied(machines, held.as_ref(), machine.origin.id()).await?;
        Ok(Some(server.ok_or_else(|| machines.provider().refuse(id, Refusal::Absent))?))
    }

    // --- [CONNECTIONS]

    pub(crate) async fn open(&self, machine: &Machine, identities: Identities<'_>) -> Result<Client, DeploymentError> {
        let target = Target::new(self, machine, identities);
        boxed(|| target.open(None)).await
    }

    pub(super) async fn open_server(&self, machine: &Machine, server: &Observation<machines::Machine>, state: &Snapshot) -> Result<Client, DeploymentError> {
        Target::new(self, machine, state.into()).open(Some(server)).await
    }

    pub(super) async fn public_key(&self, machine: &Machine, state: &Snapshot) -> Result<String, DeploymentError> {
        Ok(Target::new(self, machine, state.into()).auth().await?.public_key().to_string())
    }

    // --- [HOST_KEYS]

    fn known_hosts(&self) -> [PathBuf; 2] { [self.host.home.join(".ssh/known_hosts"), "/etc/ssh/ssh_known_hosts".into()] }

    pub(crate) async fn enrolled(&self, machine: &Machine, state: &Snapshot, connection: &Client) -> Result<String, DeploymentError> {
        let presented = connection.host_key().to_string();
        let Some(recorded) = state.hosts.get(machine.id.name()).filter(|recorded| machine.connection.host.is_none() && **recorded != presented) else { return Ok(presented) };
        let known = HostKeys::read(self.known_hosts(), connection.config().host.clone(), connection.config().port).await?;
        is_among(&known.revoked, &public_key(recorded)?).then_some(presented).ok_or_else(|| unsupported(machine, "SSH host identity changed after planning"))
    }
}

impl Claimed<'_> {
    pub(crate) async fn enroll(&self, machine: &Machine, state: &Snapshot, connection: &Client) -> Result<String, DeploymentError> {
        let host_key = self.enrolled(machine, state, connection).await?;
        if state.hosts.get(&machine.id) != Some(&host_key) {
            self.claim.update(|draft| Ok::<_, DeploymentError>(draft.hosts.insert(machine.id.clone(), host_key.clone()))).await?;
        }
        Ok(host_key)
    }
}

impl Snapshot {
    pub(crate) fn enrolled_user(&self, machine: &Machine) -> Option<UserName> { ManagedKey::of(machine, self).map(|key| key.user.clone()).or_else(|| machine.reach().login().map(|login| login.user)) }
}

pub(super) fn scope(login: &ServerConnection) -> Option<AddressScope> { login.private.map(|is_private| if is_private { AddressScope::Private } else { AddressScope::Public }) }

fn is_among(revoked: &[PublicKey], key: &PublicKey) -> bool { revoked.iter().any(|revoked| revoked.key_data() == key.key_data()) }

fn prefer(options: ClientConfig, Algorithms { key_exchange, host_key, cipher, mac, compression }: &Algorithms) -> Result<ClientConfig, SshError> {
    let options = options.prefer(&AlgorithmKind::Kex, key_exchange)?.prefer(&AlgorithmKind::Key, host_key)?;
    options.prefer(&AlgorithmKind::Cipher, cipher)?.prefer(&AlgorithmKind::Mac, mac)?.prefer(&AlgorithmKind::Compression, compression)
}
