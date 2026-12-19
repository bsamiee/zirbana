use core::fmt;
use core::num::NonZero;

use schemars::JsonSchema;
use serde::Deserialize;

use crate::{By, Field, Host, Id, Kind, Refusal, Role, Subject, UserName, aws, azure, builder, digitalocean, google, hostinger};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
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

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema)]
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

    pub(crate) fn conflict(&self, environment: &Subject) -> Option<Refusal> {
        let by = match (&self.capacity, self.server.as_ref()?) {
            (Capacity::Digitalocean(spec), Server::Droplet { .. }) => spec.region.as_deref().is_none_or(str::is_empty).then_some(By::Region)?,
            (Capacity::Ssh(_), _) | (_, Server::Droplet { .. }) => By::Provider,
            (_, Server::Existing { .. }) => return None,
        };
        Some(Refusal::Unhonored { subject: Box::new(Subject::from(&self.id)), field: Field::Server, by, within: Box::new(environment.clone()) })
    }
}

#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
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
    },
    #[serde(rename = "digitalocean.droplet")]
    #[schemars(transform = builder(&["image"]))]
    Droplet {
        #[schemars(description = "An image slug or numeric ID in the declared region.")]
        image: String,
        #[schemars(description = "VPC UUID. Omit to use the regional default VPC.")]
        vpc: Option<String>,
        #[serde(default)]
        ipv6: bool,
    },
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema)]
#[schemars(description = "What a machine runs on: a server a vendor rents, or a machine a project owns.")]
pub enum Capacity {
    #[serde(rename = "ssh")]
    #[schemars(description = "A machine a project owns, reached over SSH.")]
    #[schemars(transform = Role::Builder { name: "ssh", module: "zirbana", positional: vec![] })]
    Ssh(Ssh),
    #[serde(rename = "digitalocean.server")]
    #[schemars(description = "A Droplet DigitalOcean rents, by its size and an optional region.")]
    #[schemars(transform = Role::Builder { name: "server", module: "zirbana/digitalocean", positional: vec![] })]
    Digitalocean(digitalocean::Server),
    #[serde(rename = "aws.ec2")]
    #[schemars(transform = Role::Builder { name: "ec2", module: "zirbana/aws", positional: vec![] })]
    Aws(aws::Ec2),
    #[serde(rename = "azure.virtualMachine")]
    #[schemars(transform = Role::Builder { name: "virtualMachine", module: "zirbana/azure", positional: vec![] })]
    Azure(azure::VirtualMachine),
    #[serde(rename = "google.compute")]
    #[schemars(transform = Role::Builder { name: "compute", module: "zirbana/google", positional: vec![] })]
    Google(google::Compute),
    #[serde(rename = "hostinger.vps")]
    #[schemars(transform = Role::Builder { name: "vps", module: "zirbana/hostinger", positional: vec![] })]
    Hostinger(hostinger::Vps),
}

impl Capacity {
    #[must_use]
    pub const fn credential(&self) -> Option<&'static [&'static [&'static str]]> {
        match self {
            Self::Ssh(_) => None,
            Self::Digitalocean(_) => Some(digitalocean::CREDENTIAL),
            Self::Aws(_) => Some(aws::CREDENTIAL),
            Self::Azure(_) => Some(azure::CREDENTIAL),
            Self::Google(_) => Some(google::CREDENTIAL),
            Self::Hostinger(_) => Some(hostinger::CREDENTIAL),
        }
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
        }
    }
}
