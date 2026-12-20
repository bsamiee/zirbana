use core::fmt;
use core::num::NonZero;
use std::borrow::Cow;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::contract::{Role, builder};
use crate::environment::Environment;
use crate::error::{By, Field, Refusal, Subject};
use crate::identity::{Id, Kind};
use crate::local::UserName;
use crate::names::{Host, VariableName};
use crate::provider::{aws, azure, digitalocean, google, hostinger, incus};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "A machine of an environment, and what it runs on.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Role::Builder { name: "machine", module: "zirbana", positional: vec!["id", "capacity"] })]
pub struct Machine {
    #[schemars(description = "Identity of this machine: `machine:` and the name its writer chose.")]
    #[schemars(transform = Role::Identity)]
    pub id: Id<{ Kind::Machine }>,
    #[schemars(description = "What it runs on: a server a vendor rents, or a machine a project owns.")]
    pub capacity: Capacity,
    #[schemars(description = "An existing provider instance to use, or a server to provision. Without it a provider capacity only describes an offering.")]
    pub server: Option<Server> = None,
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

    pub(crate) fn refusals(&self, environment: &Environment) -> impl Iterator<Item = Refusal> {
        let attached = || environment.subnets_for(&self.id).any(|(network, _)| network.provider.as_ref().is_some_and(|provider| provider.hosts(&self.capacity)));
        let required_user = |user: &UserName| (*user == UserName::default()).then_some((Field::User, By::NonRoot));
        let binding = |native| (!native && !attached()).then_some((Field::Server, By::NetworkBinding));
        let reasons = match (&self.capacity, self.server.as_ref()) {
            (Capacity::Digitalocean(spec), Some(Server::Droplet { .. })) => [spec.region.as_deref().is_none_or(str::is_empty).then_some((Field::Server, By::Region)), None],
            (Capacity::Hostinger(spec), Some(Server::Vps(_))) => [spec.data_center.is_none().then_some((Field::Server, By::DataCenter)), None],
            (Capacity::Aws(_), Some(Server::Ec2(spec))) => [binding(spec.subnet.is_some()), None],
            (Capacity::Google(_), Some(Server::Compute(spec))) => [required_user(&spec.user), binding(spec.network.is_some() || spec.subnetwork.is_some())],
            (Capacity::Azure(_), Some(Server::VirtualMachine(spec))) => [required_user(&spec.user), None],
            (Capacity::Ssh(_), Some(_)) => [Some((Field::Server, By::Provider)), None],
            (Capacity::Incus(_), Some(Server::Incus(_))) | (_, Some(Server::Existing { .. }) | None) => [None, None],
            (_, Some(Server::Droplet { .. } | Server::Ec2(_) | Server::Compute(_) | Server::VirtualMachine(_) | Server::Vps(_) | Server::Incus(_))) => [Some((Field::Server, By::Provider)), None],
        };
        reasons.into_iter().flatten().map(move |(field, by)| Refusal::Unhonored { subject: Box::new(Subject::from(&self.id)), field, by, within: Box::new(Subject::from(&environment.id)) })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ServerConnection<'server> {
    pub user: Cow<'server, UserName>,
    pub port: NonZero<u16>,
    pub private: bool,
}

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
    #[schemars(transform = builder(&["resourceGroup", "image", "networkInterface", "user"]))]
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
#[schemars(rename = "RetireMachine", transform = Role::Builder { name: "retireMachine", module: "zirbana", positional: vec!["machine", "capacity", "providerId"] })]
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

impl ProviderLocation<'_> {
    pub(crate) fn compatible_with(self, other: Self) -> bool {
        let known = |left: Option<&str>, right: Option<&str>| left.zip(right).is_none_or(|(left, right)| left == right);
        match (self, other) {
            (Self::Aws { region, zone }, Self::Aws { region: target, zone: target_zone }) => region == target && known(zone, target_zone),
            (Self::Azure { subscription, region, zone }, Self::Azure { subscription: account, region: target, zone: target_zone }) =>
                subscription == account && region.eq_ignore_ascii_case(target) && known(zone, target_zone),
            (Self::Digitalocean { region }, Self::Digitalocean { region: target }) => known(region, target),
            (Self::Google { project, zone }, Self::Google { project: account, zone: target }) => project == account && zone == target,
            (Self::Incus { endpoint, project }, Self::Incus { endpoint: owner, project: account }) => endpoint == owner && project == account,
            _ => false,
        }
    }
}

impl Capacity {
    #[must_use]
    pub const fn credential(&self) -> Option<&'static [&'static [&'static str]]> {
        match self {
            Self::Ssh(_) | Self::Incus(incus::Machine { endpoint: incus::Endpoint::Unix(_), .. }) => None,
            Self::Digitalocean(_) => Some(digitalocean::CREDENTIAL),
            Self::Aws(_) => Some(aws::CREDENTIAL),
            Self::Azure(_) => Some(azure::CREDENTIAL),
            Self::Google(_) => Some(google::CREDENTIAL),
            Self::Hostinger(_) => Some(hostinger::CREDENTIAL),
            Self::Incus(_) => Some(incus::CREDENTIAL),
        }
    }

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

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod assets;
