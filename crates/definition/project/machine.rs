use core::fmt;
use core::num::NonZero;
use std::borrow::Cow;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::environment::Environment;
use crate::errors::{Refusal, Site, listed};
use crate::names::{Host, Name, UserName, VariableName};
use crate::project::{cycles, index};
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
    #[schemars(description = "What it runs on: a server a provider rents, or a machine a project owns.")]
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

    pub(crate) fn check(&self, environment: &Environment) -> Option<Refusal> {
        const UNATTACHED: &str = "needs a native subnet or a network this environment attaches it to";
        let attached = || environment.subnets_for(&self.id).any(|(network, _)| network.provider.as_ref().is_some_and(|provider| provider.hosts(&self.capacity)));
        let present = |value: &Option<String>| value.as_deref().is_some_and(|text| !text.is_empty());
        let reason = match (&self.capacity, self.server.as_ref()?) {
            (Capacity::Ssh(_), _) => "is reached over SSH, where no provider supplies a server",
            (Capacity::Digitalocean(spec), Server::Droplet { .. }) if !present(&spec.region) => "needs a DigitalOcean region",
            (Capacity::Hostinger(spec), Server::Vps(_)) if spec.data_center.is_none() => "needs a Hostinger data center",
            (Capacity::Aws(_), Server::Ec2(spec)) if !present(&spec.subnet) && !attached() => UNATTACHED,
            (Capacity::Google(_), Server::Compute(google::Launch { user, .. })) | (Capacity::Azure(_), Server::VirtualMachine(azure::Launch { user, .. })) if *user == UserName::default() =>
                "needs a login other than `root`",
            (Capacity::Google(_), Server::Compute(spec)) if !present(&spec.network) && !present(&spec.subnetwork) && !attached() => UNATTACHED,
            (_, Server::Existing { .. })
            | (Capacity::Digitalocean(_), Server::Droplet { .. })
            | (Capacity::Hostinger(_), Server::Vps(_))
            | (Capacity::Aws(_), Server::Ec2(_))
            | (Capacity::Google(_), Server::Compute(_))
            | (Capacity::Azure(_), Server::VirtualMachine(_))
            | (Capacity::Incus(_), Server::Incus(_)) => return None,
            (_, Server::Droplet { .. } | Server::Ec2(_) | Server::Compute(_) | Server::VirtualMachine(_) | Server::Vps(_) | Server::Incus(_)) => "names another provider than its capacity",
        };
        Some(Site::from(&self.id).key("server").refuse(reason))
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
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
#[serde(deny_unknown_fields)]
pub enum HostIdentity {
    #[schemars(description = "The host key it presents.")]
    #[serde(rename = "hostKey")]
    Key(String),
    #[schemars(description = "Public key of the authority that signs its host certificate.")]
    #[serde(rename = "hostAuthority")]
    Authority(String),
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

// --- [CAPACITY]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "What a machine runs on: a server a provider rents, or a machine a project owns.")]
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
    pub(crate) fn check(&self, environment: &Environment) -> Vec<Refusal> {
        let list = Site::from(&environment.id).key("machineAssets");
        let machines = index(environment.machines.iter().map(|machine| (&machine.id, machine)));
        let keys = self.0.iter().map(Asset::key).collect::<Vec<_>>();
        let assets = &index(keys.iter().zip(&self.0));
        let machine = |id: &Id<{ Kind::Machine }>| machines.get(id).copied().flatten();
        let missing = |id: &Id<{ Kind::Machine }>| (!machines.contains_key(id)).then(|| format!("`{}` holds no `{id}`", environment.id));
        let origin = |declared: &Asset| {
            let machine = machine(declared.scope()?).filter(|machine| declared.supported_by(&machine.capacity))?;
            let ProviderScope { credential, location } = machine.capacity.provider_scope()?;
            Some((&machine.capacity, declared.credential_scope().or(credential).cloned(), location))
        };
        let looped = &cycles(self.0.iter().zip(&keys).filter_map(|(asset, key)| assets.get_key_value(&asset.dependency()?).filter(|(_, found)| found.is_some()).map(|(&target, _)| (key, target))));
        let refused = self.0.iter().zip(&keys).enumerate().flat_map(|(position, (asset, key))| {
            let (tag, holder) = match asset {
                Asset::Disk(_) => ("disk", "scope"),
                Asset::Snapshot(_) => ("diskSnapshot", "source"),
                Asset::Address(_) => ("reservedAddress", "scope"),
                Asset::Image(_) => ("machineImage", "machine"),
            };
            let at = list.index(position).key(tag);
            let owner = asset.scope().and_then(|scope| {
                let unsupported = || machine(scope).filter(|machine| !asset.supported_by(&machine.capacity)).map(|machine| format!("{} has no {key}", machine.capacity));
                missing(scope).or_else(unsupported)
            });
            let located = origin(asset);
            let attachment = asset.attachment().and_then(|id| {
                let apart = || {
                    let (_, credential, location) = located.as_ref()?;
                    let near = machine(id)?.capacity.provider_scope().is_some_and(|target| credential.as_ref() == target.credential && asset.compatible_with(*location, target.location));
                    (!near).then(|| format!("`{id}` is at another provider, account or location than {key}"))
                };
                missing(id).or_else(apart)
            });
            let dependency = asset.dependency();
            let absent = dependency.as_ref().filter(|dependency| !assets.contains_key(dependency)).map(|dependency| format!("`{}` holds no {dependency}", environment.id));
            let source = dependency.as_ref().and_then(|dependency| assets.get(dependency).copied().flatten()).filter(|source| matches!(source, Asset::Snapshot(_))).and_then(|source| {
                let (_, credential, location) = located.as_ref()?;
                let scope = source.dependency().map_or(Some(source), |target| assets.get(&target).copied().flatten())?;
                let (_, previous, from) = origin(scope)?;
                (credential != &previous || !source.compatible_with(from, *location)).then(|| format!("{} is at another provider, account or location than {key}", source.key()))
            });
            let cyclic = looped.contains(key).then(|| format!("{key} is made from itself"));
            let refusals = [(holder, owner), ("attachment", attachment), ("source", absent), ("source", source), ("source", cyclic)];
            let options = located.iter().flat_map(|(capacity, ..)| asset.unsupported(capacity)).map(|field| at.key(field).refuse(format!("{key} takes no such option at its provider")));
            refusals.into_iter().filter_map(|(field, reason)| reason.map(|reason| at.key(field).refuse(reason))).chain(options).collect::<Vec<_>>()
        });
        listed(&list, &keys).into_iter().chain(refused).collect()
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
    const fn supported_by(&self, capacity: &Capacity) -> bool { !matches!(capacity, Capacity::Ssh(_) | Capacity::Hostinger(_)) && !matches!((self, capacity), (Self::Address(_), Capacity::Incus(_))) }

    fn unsupported(&self, capacity: &Capacity) -> impl Iterator<Item = &'static str> {
        let placement = match (self, capacity) {
            (Self::Disk(Disk { placement: Some(DiskPlacement::ResourceGroup(_)), .. }) | Self::Address(ReservedAddress { resource_group: Some(_), .. }), Capacity::Azure(_))
            | (Self::Disk(Disk { placement: Some(DiskPlacement::StoragePool(_)), .. }), Capacity::Incus(_)) => None,
            (Self::Disk(Disk { placement: Some(_), .. }), _) => Some("placement"),
            (Self::Address(ReservedAddress { resource_group: Some(_), .. }), _) => Some("resourceGroup"),
            _ => None,
        };
        let attachment = match (self, capacity) {
            (
                Self::Disk(Disk { attachment: Some(DiskAttachment { slot: Some(DiskSlot::Lun(_)), .. }), .. }),
                Capacity::Aws(_) | Capacity::Google(_) | Capacity::Incus(_) | Capacity::Digitalocean(_),
            )
            | (Self::Disk(Disk { attachment: Some(DiskAttachment { slot: Some(DiskSlot::Device(_)), .. }), .. }), Capacity::Azure(_) | Capacity::Digitalocean(_))
            | (Self::Address(ReservedAddress { attachment: Some(AddressAttachment { interface: Some(_), .. }), .. }), Capacity::Digitalocean(_)) => Some("attachment"),
            _ => None,
        };
        let family = match (self, capacity) {
            (Self::Address(ReservedAddress { source: AddressSource::Allocate { family: AddressFamily::Ipv6 }, .. }), Capacity::Aws(_) | Capacity::Google(_)) => Some("source"),
            _ => None,
        };
        [placement, attachment, family].into_iter().flatten()
    }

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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, derive_more::Display)]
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

pub(crate) fn check_jumps(environment: &Environment) -> Vec<Refusal> {
    let jumps = || environment.machines.iter().filter_map(|machine| Some((&machine.id, machine.connection.jump.as_ref()?)));
    let looped = cycles(jumps().map(|(id, jump)| (id.name(), jump.name())));
    let refused = jumps().filter_map(|(id, jump)| {
        let reason = match environment.machines.iter().any(|machine| machine.id == *jump) {
            false => format!("`{}` holds no `{jump}`", environment.id),
            true if looped.contains(id.name()) => "its jump machines lead back to itself".to_owned(),
            true => return None,
        };
        Some(Site::from(id).keys(&["connection", "jump"]).refuse(reason))
    });
    refused.collect()
}
