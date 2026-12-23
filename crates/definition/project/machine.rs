use core::fmt;
use core::num::NonZero;
use std::borrow::Cow;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::environment::Environment;
use crate::errors::{By, Field, Refusal, Subject, grouped};
use crate::names::{Host, Name, UserName, VariableName};
use crate::project::{Index, Lookup, cycles, duplicates};
use crate::provider::{aws, azure, digitalocean, google, hostinger, incus};
use crate::quantities::{Duration, Size};
use crate::reference::{Id, Kind};
use crate::schema::{Annotation, builder};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "A machine of an environment, and what it runs on.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "machine", module: "zirbana", positional: vec!["id", "capacity"] })]
pub struct Machine {
    #[schemars(description = "Identity of this machine: `machine:` and the name its writer chose.")]
    #[schemars(transform = Annotation::Identity)]
    pub id: Id<{ Kind::Machine }>,
    #[schemars(description = "What it runs on: a server a vendor rents, or a machine a project owns.")]
    pub capacity: Capacity,
    #[schemars(description = "An existing provider instance to use, or a server to provision. Without it a provider capacity only describes an offering.")]
    pub server: Option<Server> = None,
    #[schemars(description = "How SSH to it opens, where it departs from the key of the secret store and a direct route.")]
    #[serde(default)]
    pub connection: Connection = Connection { .. },
}

impl Machine {
    #[must_use]
    pub const fn uses_ssh(&self) -> bool { matches!(self.capacity, Capacity::Ssh(_)) || self.server.is_some() }

    #[must_use]
    pub fn server_connection(&self) -> Option<ServerConnection<'_>> {
        let standard = Ssh::default_port();
        let (user, port, private) = match self.server.as_ref()? {
            Server::Existing { user, port, private, .. } => (Cow::Borrowed(user), *port, *private),
            Server::Droplet { .. } => (Cow::Owned(UserName::default()), standard, false),
            Server::Ec2(aws::Launch { user, private, public_ip, .. }) => (Cow::Borrowed(user), standard, *private || *public_ip == Some(false)),
            Server::Compute(google::Launch { user, private, external_ip, .. }) => (Cow::Borrowed(user), standard, *private || !*external_ip),
            Server::VirtualMachine(azure::Launch { user, private, .. }) => (Cow::Borrowed(user), standard, *private),
            Server::Vps(hostinger::Launch { user, .. }) => (Cow::Borrowed(user), standard, false),
            Server::Incus(incus::Launch { user, private, .. }) => (Cow::Borrowed(user), standard, private.unwrap_or(true)),
        };
        Some(ServerConnection { user, port, private })
    }

    #[must_use]
    pub fn provisioning(&self) -> Option<&Server> { self.server.as_ref().filter(|server| !matches!(server, Server::Existing { .. })) }

    pub(crate) fn check(&self, environment: &Environment) -> impl Iterator<Item = Refusal> {
        let attached = || environment.subnets_for(&self.id).any(|(network, _)| network.provider.as_ref().is_some_and(|provider| provider.hosts(&self.capacity)));
        let present = |value: Option<&str>| value.is_some_and(|text| !text.is_empty());
        let required_user = |user: &UserName| (*user == UserName::default()).then_some((Field::User, By::NonRoot));
        let binding = |native| (!native && !attached()).then_some((Field::Server, By::NetworkBinding));
        let reasons = match (&self.capacity, self.server.as_ref()) {
            (Capacity::Digitalocean(spec), Some(Server::Droplet { .. })) => [(!present(spec.region.as_deref())).then_some((Field::Server, By::Region)), None],
            (Capacity::Hostinger(spec), Some(Server::Vps(_))) => [spec.data_center.is_none().then_some((Field::Server, By::DataCenter)), None],
            (Capacity::Aws(_), Some(Server::Ec2(spec))) => [binding(present(spec.subnet.as_deref())), None],
            (Capacity::Google(_), Some(Server::Compute(spec))) => [required_user(&spec.user), binding(present(spec.network.as_deref()) || present(spec.subnetwork.as_deref()))],
            (Capacity::Azure(_), Some(Server::VirtualMachine(spec))) => [required_user(&spec.user), None],
            (Capacity::Ssh(_), Some(_)) => [Some((Field::Server, By::Provider)), None],
            (Capacity::Incus(_), Some(Server::Incus(_))) | (_, Some(Server::Existing { .. }) | None) => [None, None],
            (_, Some(Server::Droplet { .. } | Server::Ec2(_) | Server::Compute(_) | Server::VirtualMachine(_) | Server::Vps(_) | Server::Incus(_))) => [Some((Field::Server, By::Provider)), None],
        };
        reasons.into_iter().flatten().map(move |(field, by)| Refusal::Unhonored { subject: Box::new(Subject::from(&self.id)), field, by, within: Box::new(Subject::from(&environment.id)) })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "A machine a project owns, reached over SSH by a user who holds passwordless sudo there, its key held in the secret store \
    by machine name.")]
#[serde(deny_unknown_fields)]
pub struct Ssh {
    #[schemars(description = "Its IP address or host name.")]
    pub host: Host,
    #[schemars(description = "User it is reached as: `root` unless stated.")]
    #[serde(default)]
    pub user: UserName,
    #[schemars(description = "TCP port of its SSH server: 22 unless stated.")]
    #[serde(default = "Ssh::default_port")]
    pub port: NonZero<u16> = Self::default_port(),
}

impl Ssh {
    #[must_use]
    pub const fn default_port() -> NonZero<u16> { const { NonZero::new(22).unwrap() } }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ServerConnection<'server> {
    pub user: Cow<'server, UserName>,
    pub port: NonZero<u16>,
    pub private: bool,
}

// --- [CONNECTION]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(rename = "MachineConnection", description = "How SSH to a machine opens.")]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Connection {
    #[schemars(description = "What signs the login. Unless stated, it is the private key the secret store holds by machine name.")]
    pub identity: Option<Identity> = None,
    #[schemars(description = "What the machine proves itself by. Unless stated, the first `apply` learns its host key and later ones require it.")]
    pub host: Option<HostIdentity> = None,
    #[schemars(description = "Machine of this environment to connect through.")]
    pub jump: Option<Id<{ Kind::Machine }>> = None,
    #[schemars(description = "Longest wait for one connection to open and log in: 30 seconds unless stated.")]
    pub timeout: Duration = Duration::from_secs(const { NonZero::new(30).unwrap() }),
    #[schemars(description = "Silence after which the machine is asked whether it still answers: 15 seconds unless stated.")]
    pub keepalive: Duration = Duration::from_secs(const { NonZero::new(15).unwrap() }),
    #[schemars(description = "Unanswered questions that end the connection: 3 unless stated.")]
    pub unanswered: NonZero<u16> = const { NonZero::new(3).unwrap() },
    #[schemars(description = "Commands and streams open on it at once: as many as the work needs unless stated. OpenSSH accepts 10 by its own `MaxSessions`.")]
    pub sessions: Option<NonZero<u16>> = None,
    #[schemars(description = "Algorithms offered to the machine, by their SSH names and most preferred first.")]
    pub algorithms: Algorithms = Algorithms { .. },
}

impl Default for Connection {
    fn default() -> Self { Self { .. } }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(rename = "SshIdentity", description = "What signs an SSH login in place of the secret store's private key alone.")]
#[serde(deny_unknown_fields)]
pub enum Identity {
    #[serde(rename = "sshAgent")]
    #[schemars(description = "An identity an SSH agent holds. No private key is asked for.")]
    #[schemars(transform = builder(&[]))]
    Agent {
        #[schemars(description = "Public key of the identity in OpenSSH form, required where the agent holds more than one. A certificate the agent holds for it is preferred.")]
        key: Option<String>,
        #[schemars(description = "Socket of the agent: `SSH_AUTH_SOCK` unless stated.")]
        socket: Option<String>,
    },
    #[serde(rename = "sshCertificate")]
    #[schemars(description = "An OpenSSH certificate of the secret store's private key.")]
    #[schemars(transform = builder(&["certificate"]))]
    Certificate {
        #[schemars(description = "The certificate, as its `-cert.pub` file holds it.")]
        certificate: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "What a machine proves its identity by, in OpenSSH form.")]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum HostIdentity {
    #[schemars(description = "The host key it presents.")]
    HostKey(String),
    #[schemars(description = "Public key of the authority that signs its host certificate.")]
    HostAuthority(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(rename = "SshAlgorithms", description = "SSH algorithms by kind. Those of an empty list are the engine's own choice.")]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Algorithms {
    pub key_exchange: Vec<String> = Vec::new(),
    pub host_key: Vec<String> = Vec::new(),
    pub cipher: Vec<String> = Vec::new(),
    pub mac: Vec<String> = Vec::new(),
    pub compression: Vec<String> = Vec::new(),
}

pub(crate) fn check_jumps(environment: &Environment) -> Vec<Refusal> {
    let within = Subject::from(&environment.id);
    let jumps = || environment.machines.iter().filter_map(|machine| Some((&machine.id, machine.connection.jump.as_ref()?)));
    let declared = |jump: &Id<{ Kind::Machine }>| environment.machines.iter().any(|machine| machine.id == *jump);
    let unresolved = jumps().filter(|(_, jump)| !declared(jump)).map(|(id, jump)| Refusal::Unresolved { subject: id.into(), names: jump.into(), within: Box::new(within.clone()) });
    let looped = cycles(jumps().map(|(id, jump)| (id.name(), jump.name())));
    let circular = jumps().filter(|(id, _)| looped.contains(id.name())).map(|(id, _)| Refusal::unhonored(id.into(), Field::Jump, By::JumpCycle, &within));
    unresolved.chain(circular).collect()
}

// --- [CAPACITY]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "What a machine runs on: a server a vendor rents, or a machine a project owns.")]
pub enum Capacity {
    #[serde(rename = "ssh")]
    #[schemars(description = "A machine a project owns, reached over SSH.")]
    #[schemars(transform = builder(&[]))]
    Ssh(Ssh),
    #[serde(rename = "digitalocean.server")]
    #[schemars(description = "A Droplet DigitalOcean rents, by its size and an optional region.")]
    #[schemars(transform = builder(&[]))]
    Digitalocean(digitalocean::Server),
    #[serde(rename = "aws.ec2")]
    #[schemars(transform = builder(&[]))]
    Aws(aws::Ec2),
    #[serde(rename = "azure.virtualMachine")]
    #[schemars(transform = builder(&[]))]
    Azure(azure::VirtualMachine),
    #[serde(rename = "google.compute")]
    #[schemars(transform = builder(&[]))]
    Google(google::Compute),
    #[serde(rename = "hostinger.vps")]
    #[schemars(transform = builder(&[]))]
    Hostinger(hostinger::Vps),
    #[serde(rename = "incus.machine")]
    #[schemars(transform = builder(&[]))]
    Incus(incus::Machine),
}

impl Capacity {
    #[must_use]
    pub fn credential_scope(&self) -> Option<&VariableName> { self.provider_scope()?.credential }

    #[must_use]
    pub fn provider_scope(&self) -> Option<ProviderScope<'_>> {
        let (credential, location) = match self {
            Self::Ssh(_) => return None,
            Self::Digitalocean(spec) => (&spec.credential, ProviderLocation::Digitalocean { region: spec.region.as_deref() }),
            Self::Aws(spec) => (&spec.credential, ProviderLocation::Aws { region: &spec.region, zone: spec.zone.as_deref() }),
            Self::Azure(spec) => (&spec.credential, ProviderLocation::Azure { subscription: &spec.subscription, region: &spec.region, zone: spec.zone.as_deref() }),
            Self::Google(spec) => (&spec.credential, ProviderLocation::Google { project: &spec.project, zone: &spec.zone }),
            Self::Hostinger(spec) => (&spec.credential, ProviderLocation::Hostinger { data_center: spec.data_center }),
            Self::Incus(spec) => (&spec.credential, ProviderLocation::Incus { endpoint: &spec.endpoint, project: &spec.project }),
        };
        Some(ProviderScope { credential: credential.as_ref(), location })
    }
}

impl fmt::Display for Capacity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ssh(ssh) => write!(f, "SSH {}@{}", ssh.user.as_ref(), ssh.host.as_ref()),
            Self::Digitalocean(server) => {
                write!(f, "DigitalOcean {}", server.size)?;
                server.region.as_ref().map_or(Ok(()), |region| write!(f, " in {region}"))
            }
            Self::Aws(instance) => write!(f, "AWS EC2 {} in {}", instance.instance_type, instance.zone.as_deref().unwrap_or(&instance.region)),
            Self::Azure(vm) => {
                write!(f, "Azure VM {} in {}", vm.size, vm.region)?;
                vm.zone.as_ref().map_or(Ok(()), |zone| write!(f, " zone {zone}"))
            }
            Self::Google(vm) => write!(f, "Google Cloud Compute Engine {} in {}/{}", vm.machine_type, vm.project, vm.zone),
            Self::Hostinger(vps) => {
                write!(f, "Hostinger VPS {}", vps.plan)?;
                vps.data_center.map_or(Ok(()), |center| write!(f, " in data center {center}"))
            }
            Self::Incus(machine) => write!(f, "Incus project {}", machine.project),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ProviderScope<'machine> {
    pub credential: Option<&'machine VariableName>,
    pub location: ProviderLocation<'machine>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ProviderLocation<'machine> {
    Aws { region: &'machine str, zone: Option<&'machine str> },
    Azure { subscription: &'machine str, region: &'machine str, zone: Option<&'machine str> },
    Digitalocean { region: Option<&'machine str> },
    Google { project: &'machine str, zone: &'machine str },
    Hostinger { data_center: Option<NonZero<u64>> },
    Incus { endpoint: &'machine incus::Endpoint, project: &'machine str },
}

impl<'machine> ProviderLocation<'machine> {
    #[must_use]
    pub const fn zone(self) -> Option<&'machine str> {
        match self {
            Self::Aws { zone, .. } | Self::Azure { zone, .. } => zone,
            Self::Google { zone, .. } => Some(zone),
            Self::Digitalocean { .. } | Self::Hostinger { .. } | Self::Incus { .. } => None,
        }
    }
}

// --- [SERVERS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "A server that supplies a machine's declared provider capacity.")]
pub enum Server {
    #[serde(rename = "existing")]
    #[schemars(transform = builder(&["id"]))]
    Existing {
        #[schemars(description = "The Droplet ID, EC2 instance ID, Compute Engine instance name, Azure VM resource ID or Hostinger VPS ID.")]
        id: String,
        #[serde(default)]
        user: UserName,
        #[serde(default = "Ssh::default_port")]
        port: NonZero<u16>,
        #[serde(default)]
        #[schemars(description = "Use a private address reachable from the engine.")]
        private: bool,
        #[serde(default)]
        policy: ExistingPolicy,
    },
    #[serde(rename = "digitalocean.droplet")]
    #[schemars(transform = builder(&["image"]))]
    Droplet {
        #[schemars(description = "An image slug or numeric ID in the declared region.")]
        image: String,
        #[schemars(description = "VPC UUID. Omit to use the regional default VPC.")]
        vpc: Option<String>,
        #[schemars(description = "An existing subnet UUID. Omit when a declared subnet assigns this machine.")]
        #[serde(skip_serializing_if = "Option::is_none")]
        subnet: Option<String>,
        #[serde(default)]
        ipv6: bool,
    },
    #[serde(rename = "aws.instance")]
    #[schemars(transform = builder(&["ami", "user"]))]
    Ec2(aws::Launch),
    #[serde(rename = "google.instance")]
    #[schemars(transform = builder(&["image", "user"]))]
    Compute(google::Launch),
    #[serde(rename = "azure.vm")]
    #[schemars(transform = builder(&["resourceGroup", "image", "user"]))]
    VirtualMachine(azure::Launch),
    #[serde(rename = "hostinger.order")]
    #[schemars(transform = builder(&["price", "template"]))]
    Vps(hostinger::Launch),
    #[serde(rename = "incus.instance")]
    #[schemars(transform = builder(&["image"]))]
    Incus(incus::Launch),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ExistingPolicy {
    #[default]
    #[schemars(description = "Use the machine without acquiring provider ownership.")]
    Observe,
    #[schemars(description = "Adopt the observed machine under the environment's ownership.")]
    Adopt,
    #[schemars(description = "Adopt the observed machine and reconcile its declared provider size.")]
    Resize,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "RetireMachine", transform = Annotation::Builder { name: "retireMachine", module: "zirbana", positional: vec!["machine", "capacity", "providerId"] })]
pub struct Retirement {
    pub machine: Id<{ Kind::Machine }>,
    #[schemars(description = "The account and location of the recorded machine.")]
    pub capacity: Capacity,
    #[schemars(description = "The native resource identity to retire. It must be recorded under this environment's ownership.")]
    pub provider_id: String,
    #[serde(default)]
    pub storage: StorageDisposition,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum StorageDisposition {
    #[default]
    Retain,
    Delete,
}

// --- [THIS_COMPUTER]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Docker of this computer, as a writer departs from the engine's own choices.")]
#[serde(deny_unknown_fields)]
pub struct Docker {
    #[schemars(description = "Processors for the Linux guest on macOS. Lima chooses the initial count when omitted.")]
    pub cpus: Option<NonZero<u16>> = None,
    #[schemars(description = "Memory for the Linux guest on macOS. Lima chooses the initial size when omitted.")]
    pub memory: Option<Size> = None,
    #[schemars(description = "When Docker starts, where the engine starts it on first use otherwise.")]
    pub start: Option<DockerStart> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "When Docker of this computer starts, as a writer departs from its start on first use.")]
#[serde(rename_all = "lowercase")]
pub enum DockerStart {
    #[schemars(description = "With its user's login.")]
    Login,
}

// --- [ASSETS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(transparent)]
#[schemars(rename = "MachineAssets")]
pub struct Assets(pub Vec<Asset>);

impl Assets {
    pub fn assets(&self) -> impl Iterator<Item = &Asset> { self.0.iter() }

    pub(crate) fn check(&self, environment: &Environment) -> Vec<Refusal> {
        let within = Subject::from(&environment.id);
        let assets = grouped::<_, _, Vec<_>>(self.assets().map(|asset| (asset.key(), [asset])));
        let machines = Index::new(environment.machines.iter().map(|machine| (&machine.id, machine)));
        let unresolved = |key: &AssetKey, names: Subject| Refusal::Unresolved { subject: Subject::MachineAsset(key.clone()), names, within: Box::new(within.clone()) };
        let unique_asset = |target: AssetKey| match assets.get(&target).map(Vec::as_slice) {
            Some(&[single]) => Some(single),
            _ => None,
        };
        let reject = |key: &AssetKey, field: Field, by: By| Refusal::unhonored(Subject::MachineAsset(key.clone()), field, by, &within);
        let resolved_scope = |declared: &Asset| {
            let machine = machines.get(declared.scope()?).unique()?;
            supports(declared, &machine.capacity).then_some(())?;
            let ProviderScope { credential, location } = machine.capacity.provider_scope()?;
            Some((&machine.capacity, declared.credential_scope().or(credential).cloned(), location))
        };
        let receipts = duplicates(self.assets().map(|asset| Subject::MachineAsset(asset.key())), within.clone());
        let scopes = assets.iter().flat_map(|(key, rows)| rows.iter().map(move |&asset| (key, asset))).flat_map(|(key, asset)| {
            let owner = asset.scope().and_then(|scope| match machines.get(scope) {
                Lookup::Found(machine) if !supports(asset, &machine.capacity) => Some(reject(key, if matches!(asset, Asset::Image(_)) { Field::Machine } else { Field::Scope }, By::AssetProvider)),
                Lookup::Found(_) | Lookup::Ambiguous => None,
                Lookup::Missing => Some(unresolved(key, Subject::from(scope))),
            });
            let origin = resolved_scope(asset);
            let attachment = asset.attachment().and_then(|id| match (machines.get(id), origin.as_ref()) {
                (Lookup::Missing, _) => Some(unresolved(key, Subject::from(id))),
                (Lookup::Found(machine), Some((_, credential, location)))
                    if machine.capacity.provider_scope().is_none_or(|target| credential.as_ref() != target.credential || !asset.compatible_with(*location, target.location)) =>
                    Some(reject(key, Field::Attachment, By::AssetLocality)),
                _ => None,
            });
            let source_locality = asset.dependency().and_then(unique_asset).and_then(|source| {
                let Asset::Snapshot(_) = source else { return None };
                let (_, credential, location) = origin.as_ref()?;
                let scope = source.dependency().map_or(Some(source), unique_asset)?;
                let (_, previous, from) = resolved_scope(scope)?;
                (credential != &previous || !source.compatible_with(from, *location)).then(|| reject(key, Field::Source, By::AssetLocality))
            });
            let unsupported = origin.as_ref().map_or([None, None, None], |(capacity, _, _)| {
                let placement = match (asset, *capacity) {
                    (Asset::Disk(Disk { placement: Some(DiskPlacement::ResourceGroup(_)), .. }) | Asset::Address(ReservedAddress { resource_group: Some(_), .. }), Capacity::Azure(_))
                    | (Asset::Disk(Disk { placement: Some(DiskPlacement::StoragePool(_)), .. }), Capacity::Incus(_)) => None,
                    (Asset::Disk(Disk { placement: Some(_), .. }) | Asset::Address(ReservedAddress { resource_group: Some(_), .. }), _) => Some(Field::Place),
                    _ => None,
                };
                let attachment_option = match (asset, *capacity) {
                    (Asset::Disk(Disk { attachment: Some(DiskAttachment { slot: Some(DiskSlot::Lun(_)), .. }), .. }), Capacity::Aws(_) | Capacity::Google(_) | Capacity::Incus(_))
                    | (Asset::Disk(Disk { attachment: Some(DiskAttachment { slot: Some(DiskSlot::Device(_)), .. }), .. }), Capacity::Azure(_))
                    | (
                        Asset::Disk(Disk { attachment: Some(DiskAttachment { slot: Some(_), .. }), .. })
                        | Asset::Address(ReservedAddress { attachment: Some(AddressAttachment { interface: Some(_), .. }), .. }),
                        Capacity::Digitalocean(_),
                    ) => Some(Field::Attachment),
                    _ => None,
                };
                let address_family = match (asset, *capacity) {
                    (Asset::Address(ReservedAddress { source: AddressSource::Allocate { family: AddressFamily::Ipv6 }, .. }), Capacity::Aws(_) | Capacity::Google(_)) => Some(Field::Source),
                    _ => None,
                };
                [placement, attachment_option, address_family].map(|maybe_field| maybe_field.map(|field| reject(key, field, By::AssetProvider)))
            });
            [owner, attachment, source_locality].into_iter().chain(unsupported).flatten()
        });
        let table = &assets;
        let report_missing = &unresolved;
        let missing = table.iter().flat_map(move |(key, rows)| {
            rows.iter().filter_map(move |asset| {
                let dependency = asset.dependency()?;
                (!table.contains_key(&dependency)).then(|| report_missing(key, Subject::MachineAsset(dependency)))
            })
        });
        let edges = assets.iter().filter_map(|(key, rows)| {
            let [asset] = rows.as_slice() else { return None };
            let target = asset.dependency()?;
            assets.get_key_value(&target).filter(|(_, candidates)| candidates.len() == 1).map(|(target, _)| (key, target))
        });
        let looped = cycles(edges).into_iter().map(|key| reject(key, Field::Source, By::AssetCycle));
        receipts.chain(scopes).chain(missing).chain(looped).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum Asset {
    #[schemars(transform = builder(&["name", "scope", "source"]))]
    Disk(Disk),
    #[serde(rename = "diskSnapshot")]
    #[schemars(transform = builder(&["name", "source"]))]
    Snapshot(DiskSnapshot),
    #[serde(rename = "reservedAddress")]
    #[schemars(transform = builder(&["name", "scope", "source"]))]
    Address(ReservedAddress),
    #[serde(rename = "machineImage")]
    #[schemars(transform = builder(&["name", "machine"]))]
    Image(Image),
}

impl Asset {
    #[must_use]
    pub fn compatible_with(&self, source: ProviderLocation<'_>, target: ProviderLocation<'_>) -> bool {
        match (source, target) {
            (ProviderLocation::Aws { region, zone }, ProviderLocation::Aws { region: owner, zone: other }) =>
                region == owner && (!matches!(self, Self::Disk(_)) || zone.zip(other).is_none_or(|(left, right)| left == right || left.starts_with(region) != right.starts_with(region))),
            (ProviderLocation::Azure { subscription, region, zone }, ProviderLocation::Azure { subscription: account, region: owner, zone: other }) =>
                subscription.eq_ignore_ascii_case(account) && region.eq_ignore_ascii_case(owner) && (!matches!(self, Self::Disk(_)) || zone == other),
            (ProviderLocation::Digitalocean { region }, ProviderLocation::Digitalocean { region: owner }) => region.zip(owner).is_none_or(|(left, right)| left == right),
            (ProviderLocation::Google { project, zone }, ProviderLocation::Google { project: account, zone: other }) =>
                project == account && (matches!(self, Self::Snapshot(_) | Self::Image(_)) || zone == other),
            (ProviderLocation::Incus { endpoint, project }, ProviderLocation::Incus { endpoint: owner, project: account }) => endpoint == owner && project == account,
            _ => false,
        }
    }

    #[must_use]
    pub const fn credential_scope(&self) -> Option<&VariableName> {
        match self {
            Self::Disk(spec) => spec.credential.as_ref(),
            Self::Snapshot(DiskSnapshot { source: SnapshotSource::AdoptSnapshot { credential, .. }, .. }) => credential.as_ref(),
            Self::Address(spec) => spec.credential.as_ref(),
            Self::Snapshot(_) | Self::Image(_) => None,
        }
    }

    #[must_use]
    pub fn key(&self) -> AssetKey {
        match self {
            Self::Disk(spec) => AssetKey::Disk(spec.name.clone()),
            Self::Snapshot(spec) => AssetKey::Snapshot(spec.name.clone()),
            Self::Address(spec) => AssetKey::Address(spec.name.clone()),
            Self::Image(spec) => AssetKey::Image(spec.name.clone()),
        }
    }

    #[must_use]
    pub fn dependency(&self) -> Option<AssetKey> {
        match self {
            Self::Disk(Disk { source: DiskSource::Restore { snapshot, .. }, .. }) => Some(AssetKey::Snapshot(snapshot.clone())),
            Self::Snapshot(DiskSnapshot { source: SnapshotSource::CopyDisk { disk }, .. }) => Some(AssetKey::Disk(disk.clone())),
            Self::Disk(_) | Self::Snapshot(_) | Self::Address(_) | Self::Image(_) => None,
        }
    }

    #[must_use]
    pub const fn scope(&self) -> Option<&Id<{ Kind::Machine }>> {
        match self {
            Self::Disk(Disk { scope, .. })
            | Self::Snapshot(DiskSnapshot { source: SnapshotSource::AdoptSnapshot { scope, .. }, .. })
            | Self::Address(ReservedAddress { scope, .. })
            | Self::Image(Image { machine: scope, .. }) => Some(scope),
            Self::Snapshot(DiskSnapshot { source: SnapshotSource::CopyDisk { .. }, .. }) => None,
        }
    }

    #[must_use]
    pub fn attachment(&self) -> Option<&Id<{ Kind::Machine }>> {
        match self {
            Self::Disk(disk) => disk.attachment.as_ref().map(|attachment| &attachment.machine),
            Self::Address(address) => address.attachment.as_ref().map(|attachment| &attachment.machine),
            Self::Snapshot(_) | Self::Image(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum AssetKey {
    #[display("disk {_0}")]
    Disk(Name),
    #[display("snapshot {_0}")]
    Snapshot(Name),
    #[display("reserved address {_0}")]
    Address(Name),
    #[display("machine image {_0}")]
    Image(Name),
}

// --- [DISKS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Disk {
    pub name: Name,
    #[schemars(description = "Machine capacity declaration identifying this disk's provider and location. The disk can outlive the machine.")]
    pub scope: Id<{ Kind::Machine }>,
    pub source: DiskSource,
    #[schemars(description = "Attach the disk to this machine after verifying native ownership and locality.")]
    pub attachment: Option<DiskAttachment>,
    pub placement: Option<DiskPlacement>,
    #[schemars(description = "Credential prefix for this disk. Omit to use the account selected by its scope.")]
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum DiskSource {
    #[schemars(transform = builder(&["size"]))]
    #[serde(rename = "newDisk")]
    New { size: Size },
    #[schemars(transform = builder(&["id"]))]
    #[serde(rename = "adoptDisk")]
    Adopt { id: String, size: Option<Size> },
    #[schemars(transform = builder(&["snapshot", "size"]))]
    #[serde(rename = "restoreDisk")]
    Restore { snapshot: Name, size: Size },
}

impl DiskSource {
    #[must_use]
    pub const fn size(&self) -> Option<Size> {
        match self {
            Self::New { size } | Self::Restore { size, .. } => Some(*size),
            Self::Adopt { size, .. } => *size,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskAttachment {
    pub machine: Id<{ Kind::Machine }>,
    pub slot: Option<DiskSlot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum DiskSlot {
    Device(String),
    Lun(u32),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum DiskPlacement {
    ResourceGroup(String),
    StoragePool(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskSnapshot {
    pub name: Name,
    pub source: SnapshotSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum SnapshotSource {
    #[schemars(transform = builder(&["disk"]))]
    CopyDisk { disk: Name },
    #[schemars(transform = builder(&["scope", "id"]))]
    AdoptSnapshot { scope: Id<{ Kind::Machine }>, id: String, credential: Option<VariableName> },
}

// --- [ADDRESSES]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReservedAddress {
    pub name: Name,
    #[schemars(description = "Machine capacity identifying the provider and location of this address.")]
    pub scope: Id<{ Kind::Machine }>,
    pub source: AddressSource,
    pub attachment: Option<AddressAttachment>,
    #[schemars(description = "Azure resource group for the public address. Omit elsewhere.")]
    #[serde(rename = "resourceGroup")]
    pub resource_group: Option<String>,
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum AddressSource {
    #[schemars(transform = builder(&["family"]))]
    #[serde(rename = "allocateAddress")]
    Allocate { family: AddressFamily },
    #[schemars(transform = builder(&["id"]))]
    #[serde(rename = "adoptAddress")]
    Adopt { id: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AddressFamily {
    Ipv4,
    Ipv6,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddressAttachment {
    pub machine: Id<{ Kind::Machine }>,
    #[schemars(description = "Provider interface identity when the machine has no unique primary interface.")]
    pub interface: Option<String>,
}

// --- [IMAGES]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "MachineImage")]
pub struct Image {
    pub name: Name,
    #[schemars(description = "A stopped machine whose boot image is captured.")]
    pub machine: Id<{ Kind::Machine }>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn supports(asset: &Asset, capacity: &Capacity) -> bool {
    !matches!(capacity, Capacity::Ssh(_) | Capacity::Hostinger(_)) && !matches!((asset, capacity), (Asset::Address(_), Capacity::Incus(_)))
}
