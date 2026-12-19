use core::time::Duration;
use std::collections::BTreeMap;

use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, stream};
use hmac_sha256::Hash;
use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::SecretString;
use zirbana_docker::Project;
use zirbana_document::{Capacity, Machine, Name, Server, Ssh, UserName, machine_key};
use zirbana_ssh::{Connection, PublicKey, SshError, Unended};
use zirbana_state::{Allocation, EnvironmentLock, EnvironmentState};
use zirbana_vendors::Accounts;
use zirbana_vendors::compute::{DropletLaunch, DropletLaunchError, Instance};

use crate::{DeploymentError, Plan};

const FIRST_BOOT: Duration = Duration::from_mins(30);

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct Access {
    pub(crate) instance: Option<Instance>,
    pub(crate) connection: Option<Connection>,
}

impl Access {
    pub(crate) fn connected(self, target: &Name) -> Result<Connection, DeploymentError> {
        self.connection.ok_or_else(|| DeploymentError::Unsupported { target: target.clone(), reason: "the server is awaiting provisioning".to_owned() })
    }
}

struct Droplet<'definition> {
    name: String,
    tag: String,
    region: &'definition str,
    size: &'definition str,
    image: &'definition str,
    vpc: Option<&'definition str>,
    ipv6: bool,
}

impl<'definition> Droplet<'definition> {
    fn requested(project: &Project, machine: &'definition Machine) -> Result<Self, DeploymentError> {
        let (Capacity::Digitalocean(spec), Some(Server::Droplet { image, vpc, ipv6 })) = (&machine.capacity, &machine.server) else {
            return Err(unsupported(machine, "a Droplet requires DigitalOcean capacity"));
        };
        let region = spec.region.as_deref().ok_or_else(|| unsupported(machine, "choose a region for the Droplet"))?;
        let name = format!("{}.{project}", machine.id.name());
        let tag = format!("{}:{}", zirbana_plan::OWN.trim_end_matches('.'), hex::encode(Hash::hash(name.as_bytes())));
        Ok(Self { name, tag, region, size: &spec.size, image, vpc: vpc.as_deref(), ipv6: *ipv6 })
    }

    fn fingerprint(&self) -> Result<String, DeploymentError> {
        let properties = (&self.tag, self.region, self.size, self.image, self.vpc, self.ipv6);
        Ok(hex::encode(Hash::hash(&serde_json::to_vec(&properties)?)))
    }

    async fn lookup(&self, accounts: &Accounts<'_>, allocation: Option<&Allocation>, machine: &Machine, fingerprint: &str) -> Result<Option<String>, DeploymentError> {
        if allocation.is_some_and(|held| held.request != fingerprint) {
            return Err(unsupported(machine, "the recorded Droplet has a different region, size, image, network or IPv6 setting"));
        }
        let claim = accounts.droplet_id(&self.name, &self.tag).await?;
        match (allocation, claim) {
            (None, None) => Ok(None),
            (None, Some(id)) => Err(unsupported(machine, format!("Droplet {id} already has this name and tag. Select it by ID to use it"))),
            (Some(_), None) => Err(unsupported(machine, "no Droplet with the recorded ownership tag is visible. Resolve the prior allocation before requesting another server")),
            (Some(held), Some(id)) if held.id.as_ref().is_none_or(|expected| *expected == id) => Ok(Some(id)),
            (Some(_), Some(id)) => Err(unsupported(machine, format!("the tag moved to Droplet {id}"))),
        }
    }
}

enum Preparation<'definition> {
    Connected { host: String, allocation: Option<Allocation> },
    Boot { request: Droplet<'definition>, fingerprint: String, secret: &'definition SecretString, dispatch: Dispatch, known: Option<Box<PublicKey>> },
}

enum Dispatch {
    Submitted(DropletLaunch),
    Create(String),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn unsupported(machine: &Machine, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: machine.id.name().clone(), reason: reason.into() } }

fn key<'secrets>(names: &'secrets BTreeMap<String, SecretString>, machine: &Machine) -> Result<&'secrets SecretString, DeploymentError> {
    let name = machine_key(&machine.id);
    names.get(name.as_ref()).ok_or_else(|| unsupported(machine, format!("{name} is unavailable")))
}

fn login(machine: &Machine, instance: &Instance) -> Result<Ssh, DeploymentError> {
    let (user, port, private) = match &machine.server {
        Some(Server::Existing { user, port, private, .. }) => (user.clone(), *port, *private),
        _ => (UserName::default(), Ssh::default_port(), false),
    };
    let (addresses, scope) = if private { (&instance.private, "private") } else { (&instance.public, "public") };
    let address = addresses.first().ok_or_else(|| unsupported(machine, format!("server {} has no {scope} IP address", instance.id)))?;
    let host = address.to_string().parse().map_err(|error: zirbana_document::Refusal| unsupported(machine, error.to_string()))?;
    Ok(Ssh { host, user, port })
}

pub(super) async fn observe(project: &Project, machine: &Machine, accounts: &Accounts<'_>, names: &BTreeMap<String, SecretString>, state: &EnvironmentState) -> Result<Access, DeploymentError> {
    let name = machine.id.name();
    let value = key(names, machine)?;
    let held = state.servers.get(name);
    let known = known(machine, state)?;
    let id = match (&machine.capacity, &machine.server) {
        (Capacity::Ssh(ssh), None) if held.is_none() => return Ok(Access { instance: None, connection: Some(Connection::open(ssh, value, known.as_ref()).await?) }),
        (Capacity::Ssh(_), _) => return Err(unsupported(machine, "the provider instance and direct SSH address conflict")),
        (_, Some(Server::Existing { id, .. })) if held.is_none_or(|allocation| allocation.request == *id) => id.clone(),
        (_, Some(Server::Existing { .. })) => return Err(unsupported(machine, "the recorded server has a different provider reference")),
        (_, Some(Server::Droplet { .. })) => {
            let request = Droplet::requested(project, machine)?;
            let Some(id) = request.lookup(accounts, held, machine, &request.fingerprint()?).await? else {
                return Ok(Access { instance: None, connection: None });
            };
            id
        }
        (_, None) => return Err(unsupported(machine, "choose a provider instance")),
    };
    let instance = accounts.instance(&machine.capacity, &id).await?;
    if held.and_then(|server| server.id.as_ref()).is_some_and(|expected| expected != &instance.id) {
        return Err(unsupported(machine, format!("server identity changed to {}", instance.id)));
    }
    if matches!(machine.server, Some(Server::Droplet { .. })) && (known.is_none() || held.is_some_and(|allocation| allocation.action.is_some())) {
        return Ok(Access { instance: Some(instance), connection: None });
    }
    if !instance.running {
        return Err(unsupported(machine, format!("server {} is {}", instance.id, instance.state)));
    }
    let ssh = login(machine, &instance)?;
    let connection = Connection::open(&ssh, value, known.as_ref()).await?;
    Ok(Access { instance: Some(instance), connection: Some(connection) })
}

fn known(machine: &Machine, state: &EnvironmentState) -> Result<Option<PublicKey>, DeploymentError> {
    state.hosts.get(machine.id.name()).map(|line| PublicKey::from_openssh(line)).transpose().map_err(|error| unsupported(machine, error.to_string()))
}

fn enrolled(machine: &Machine, state: &EnvironmentState, connection: &Connection) -> Result<String, DeploymentError> {
    let key = connection.host_key().key_data();
    if known(machine, state)?.is_some_and(|expected| expected.key_data() != key) {
        return Err(unsupported(machine, "SSH host identity changed after planning"));
    }
    PublicKey::from(key.clone()).to_openssh().map_err(|error| unsupported(machine, error.to_string()))
}

pub(super) async fn provision(
    work: &super::machine::Work<'_>,
    plan: &Plan,
    machines: &mut BTreeMap<Name, Connection>,
    state: &mut EnvironmentState,
    lock: &mut EnvironmentLock<'_>,
) -> Result<Vec<(Name, DeploymentError)>, DeploymentError> {
    let accounts = Accounts::new(work.secrets, false);
    let prepared = stream::iter(&work.environment.machines)
        .map(async |machine| {
            let name = machine.id.name();
            let preparation = async {
                let held = state.servers.get(name);
                let planned = plan.server(name);
                if held.and_then(|server| server.id.as_ref()).is_some_and(|expected| Some(expected) != planned.map(|instance| &instance.id)) {
                    return Err(unsupported(machine, "the provider instance changed after planning"));
                }
                let connection = machines.get(name);
                let reached = || connection.ok_or_else(|| unsupported(machine, "the SSH connection was not resolved"));
                match (&machine.server, connection) {
                    (None, _) if held.is_some() => Err(unsupported(machine, "the recorded provider allocation conflicts with direct SSH")),
                    (None, _) => Ok(Preparation::Connected { host: enrolled(machine, state, reached()?)?, allocation: None }),
                    (Some(Server::Droplet { .. }), Some(connection)) => {
                        let fingerprint = Droplet::requested(work.project, machine)?.fingerprint()?;
                        if held.is_none_or(|allocation| allocation.request != fingerprint) {
                            return Err(unsupported(machine, "the recorded Droplet request changed after planning"));
                        }
                        Ok(Preparation::Connected { host: enrolled(machine, state, connection)?, allocation: None })
                    }
                    (Some(Server::Existing { id, .. }), _) => {
                        let instance = planned.ok_or_else(|| unsupported(machine, "the provider instance was not resolved"))?;
                        if held.is_some_and(|server| server.request != *id) {
                            return Err(unsupported(machine, "the recorded server has a different provider reference"));
                        }
                        let allocation = Allocation { request: id.clone(), id: Some(instance.id.clone()), action: None };
                        Ok(Preparation::Connected { host: enrolled(machine, state, reached()?)?, allocation: Some(allocation) })
                    }
                    (Some(Server::Droplet { .. }), None) => {
                        let request = Droplet::requested(work.project, machine)?;
                        let secret = key(work.secrets, machine)?;
                        let fingerprint = request.fingerprint()?;
                        let dispatch = match request.lookup(&accounts, held, machine, &fingerprint).await? {
                            Some(id) if planned.is_some_and(|instance| instance.id != id) => return Err(unsupported(machine, "the provider instance changed after planning")),
                            Some(id) => Dispatch::Submitted(DropletLaunch { id, action: held.and_then(|server| server.action) }),
                            None => {
                                let public = zirbana_ssh::public_key(secret, &request.name, UserName::default().as_ref())?.to_openssh().map_err(|error| unsupported(machine, error.to_string()))?;
                                Dispatch::Create(public)
                            }
                        };
                        Ok(Preparation::Boot { request, fingerprint, secret, dispatch, known: known(machine, state)?.map(Box::new) })
                    }
                }
            }
            .await;
            preparation.map(|operation| (machine, operation)).map_err(|error| (name.clone(), error))
        })
        .buffered(work.bound.get())
        .collect::<Vec<_>>()
        .await;
    let (prepared, rejected): (Vec<_>, Vec<_>) = prepared.into_iter().partition_result();
    NEVec::try_from_vec(rejected).map_or(Ok(()), |errors| Err(DeploymentError::Machines(errors)))?;
    let pending = prepared
        .into_iter()
        .filter_map(|(machine, prepare)| match prepare {
            Preparation::Connected { host, allocation } => {
                let name = machine.id.name();
                state.hosts.insert(name.clone(), host);
                state.servers.extend(allocation.map(|record| (name.clone(), record)));
                None
            }
            Preparation::Boot { request, fingerprint, secret, dispatch, known } => Some((machine, request, fingerprint, secret, dispatch, known)),
        })
        .collect::<Vec<_>>();
    lock.save(state).await?;

    let mut failures = Vec::new();
    let mut launches = Vec::new();
    for (machine, request, fingerprint, secret, dispatch, expected) in pending {
        let name = machine.id.name();
        let launch = match dispatch {
            Dispatch::Submitted(launch) => launch,
            Dispatch::Create(public) => {
                state.servers.insert(name.clone(), Allocation { request: fingerprint.clone(), id: None, action: None });
                lock.save(state).await?;
                let server = (request.region, request.size, request.image);
                let network = (public.as_str(), request.vpc, request.ipv6);
                match accounts.create_droplet(&request.name, &request.tag, server, network).await {
                    Ok(launch) => launch,
                    Err(DropletLaunchError::Unconfirmed(error)) => {
                        failures.push((name.clone(), error.into()));
                        continue;
                    }
                    Err(DropletLaunchError::Rejected(error)) => {
                        state.servers.remove(name);
                        lock.save(state).await?;
                        failures.push((name.clone(), error.into()));
                        continue;
                    }
                }
            }
        };
        state.servers.insert(name.clone(), Allocation { request: fingerprint, id: Some(launch.id.clone()), action: launch.action });
        lock.save(state).await?;
        launches.push((machine, launch, secret, expected));
    }
    let boots = stream::iter(launches).map(async |(machine, launch, secret, key)| (machine, boot(&accounts, machine, &launch, secret, key.as_deref()).await)).buffer_unordered(work.bound.get());
    let mut boots = core::pin::pin!(boots);
    while let Some((machine, reached)) = boots.next().await {
        let name = machine.id.name();
        match reached.and_then(|connection| enrolled(machine, state, &connection).map(|key| (connection, key))) {
            Ok((connection, key)) => {
                state.hosts.insert(name.clone(), key);
                lock.save(state).await?;
                machines.insert(name.clone(), connection);
            }
            Err(error) => failures.push((name.clone(), error)),
        }
    }
    Ok(failures)
}

async fn boot(accounts: &Accounts<'_>, machine: &Machine, launch: &DropletLaunch, value: &SecretString, known: Option<&PublicKey>) -> Result<Connection, DeploymentError> {
    let DropletLaunch { id, action } = launch;
    let delays = ExponentialBuilder::default().with_jitter().without_max_times();
    let wait = async {
        if let Some(action) = *action {
            let created = async || accounts.droplet_launch(id, action).await?.then_some(()).ok_or_else(|| unsupported(machine, format!("Droplet action {action} in progress")));
            created.retry(delays).when(|error| matches!(error, DeploymentError::Unsupported { .. })).await?;
        }
        let ready = async || accounts.launched_droplet(&machine.capacity, id).await?.ok_or_else(|| unsupported(machine, format!("Droplet {id} is awaiting an address")));
        let instance = ready.retry(delays).when(|error| matches!(error, DeploymentError::Unsupported { .. })).await?;
        let ssh = login(machine, &instance)?;
        let open = || Connection::open(&ssh, value, known);
        Ok(open.retry(delays).when(|error| matches!(error, SshError::Login { .. } | SshError::Unreached { .. } | SshError::Ssh(_))).await?)
    };
    tokio::time::timeout(FIRST_BOOT, wait).await.map_err(|error| unsupported(machine, format!("Droplet {id} first boot {error}")))?
}

pub(super) async fn initialized(machine: &Machine, connection: Connection, state: &mut EnvironmentState, lock: &mut EnvironmentLock<'_>) -> Result<Connection, DeploymentError> {
    const INITIALIZATION: [&str; 3] = ["sh", "-c", "command -v cloud-init >/dev/null 2>&1 && exec cloud-init status --wait --long; exit 0"];
    if !matches!(machine.server, Some(Server::Droplet { .. })) {
        return Ok(connection);
    }
    let check = async |reached: &Connection| {
        let answer = zirbana_ssh::ran(reached, INITIALIZATION, &[]).await?;
        match answer.status {
            0 | 2 => Ok(()),
            status => Err(SshError::Exited {
                host: reached.host().to_owned(),
                command: "cloud-init status --wait --long".to_owned(),
                status,
                said: String::from_utf8_lossy_owned([answer.stdout, answer.stderr].concat()),
            }),
        }
    };
    let disconnected = |error: &SshError| matches!(error, SshError::Unreached { .. } | SshError::Ssh(_) | SshError::Unended { reason: Unended::Statusless, .. });
    let waiting = async {
        match check(&connection).await {
            Ok(()) => Ok(connection),
            Err(error) if disconnected(&error) => {
                let reconnect = async || {
                    let reached = zirbana_ssh::again(&connection).await?;
                    check(&reached).await?;
                    Ok(reached)
                };
                reconnect.retry(ExponentialBuilder::default().with_jitter().without_max_times()).when(disconnected).await
            }
            Err(error) => Err(error),
        }
    };
    let ready = tokio::time::timeout(FIRST_BOOT, waiting).await.map_err(|error| unsupported(machine, format!("cloud-init {error}")))??;
    if state.servers.get_mut(machine.id.name()).and_then(|allocation| allocation.action.take()).is_some() {
        lock.save(state).await?;
    }
    Ok(ready)
}
