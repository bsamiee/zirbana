use core::fmt;
use core::net::IpAddr;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::BTreeMap;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_document::local::UserName;
use zirbana_document::machine::{Capacity, Server};

use crate::capacity::Hardware;
use crate::network::Attachment;
use crate::account::{Accounts, Provider};
use crate::error::{VendorsError, sdk};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct Instance {
    pub id: String,
    pub state: String,
    pub power: PowerState,
    pub region: String,
    pub zone: Option<String>,
    pub size: String,
    #[serde(flatten)]
    pub hardware: Hardware,
    pub public: Vec<IpAddr>,
    pub private: Vec<IpAddr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "lowercase")]
pub enum PowerState {
    Running,
    Stopped,
    Deallocated,
    Suspended,
    Transitioning,
    Unknown,
}

impl Instance {
    #[must_use]
    pub const fn running(&self) -> bool { matches!(self.power, PowerState::Running) }

    #[must_use]
    pub const fn stopped(&self) -> bool { matches!(self.power, PowerState::Stopped | PowerState::Deallocated) }

    #[must_use]
    pub const fn can_resize(&self, capacity: &Capacity) -> bool {
        match capacity {
            Capacity::Azure(_) => matches!(self.power, PowerState::Deallocated),
            Capacity::Aws(_) | Capacity::Digitalocean(_) | Capacity::Google(_) | Capacity::Incus(_) => self.stopped(),
            Capacity::Hostinger(_) | Capacity::Ssh(_) => false,
        }
    }

    #[must_use]
    pub fn matches_size(&self, capacity: &Capacity) -> bool {
        match capacity {
            Capacity::Aws(spec) => spec.instance_type.eq_ignore_ascii_case(&self.size),
            Capacity::Azure(spec) => spec.size.eq_ignore_ascii_case(&self.size),
            Capacity::Google(spec) => spec.machine_type == self.size,
            Capacity::Digitalocean(spec) => spec.size == self.size,
            Capacity::Hostinger(spec) => spec.plan == self.size,
            Capacity::Incus(spec) => spec.cpus.is_none_or(|limit| self.hardware.vcpus == Some(limit.get())) && spec.memory_bytes.is_none_or(|limit| self.hardware.memory_bytes == Some(limit.get())),
            Capacity::Ssh(_) => false,
        }
    }

    fn matches(&self, provider: Provider, capacity: &Capacity, match_size: bool, region: Option<&str>, zone: Option<&str>) -> Result<(), VendorsError> {
        let matches =
            (!match_size || self.matches_size(capacity)) && region.is_none_or(|region| region.eq_ignore_ascii_case(&self.region)) && zone.is_none_or(|zone| self.zone.as_deref() == Some(zone));
        matches.then_some(()).ok_or_else(|| sdk(provider, "match the declared capacity")(format!("declared {capacity}, found {self}")))
    }
}

impl fmt::Display for Instance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({}), {} in {}, {}", self.id, self.state, self.size, self.zone.as_ref().unwrap_or(&self.region), self.hardware)?;
        [("public", &self.public), ("private", &self.private)]
            .into_iter()
            .filter(|(_, addresses)| !addresses.is_empty())
            .try_for_each(|(kind, addresses)| write!(f, ", {kind} {}", addresses.iter().format(", ")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DropletLaunch {
    pub id: String,
    pub action: Option<NonZero<u64>>,
}

#[derive(Debug, Clone, Copy)]
pub struct Allocation<'declaration> {
    pub name: &'declaration str,
    pub identity: Uuid,
    pub settings: &'declaration Server,
    pub attachment: Option<&'declaration Attachment>,
}

impl Allocation<'_> {
    fn network(&self, capacity: &Capacity) -> Result<Option<(&str, &str)>, VendorsError> {
        self.attachment
            .map(|attachment| match Provider::for_capacity(capacity) {
                Some(provider) if provider == attachment.provider => Ok((attachment.vpc.as_str(), attachment.subnet.as_str())),
                _ => Err(mismatch(capacity, "the network attachment belongs to another machine provider")),
            })
            .transpose()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "provider", content = "receipt", rename_all = "kebab-case")]
pub enum AllocationReceipt {
    Aws(aws::Receipt),
    Azure(azure::Receipt),
    Google(google::Receipt),
    Digitalocean(DropletLaunch),
    Hostinger(hostinger::PurchaseReceipt),
    Incus { id: String, identity: Uuid, instance: Option<String>, operation: Option<incus::IncusOperation> },
}

impl AllocationReceipt {
    #[must_use]
    pub fn id(&self) -> Option<Cow<'_, str>> {
        match self {
            Self::Aws(held) => Some(Cow::Borrowed(held.id())),
            Self::Azure(held) => Some(Cow::Borrowed(held.id())),
            Self::Google(held) => Some(Cow::Borrowed(held.id())),
            Self::Digitalocean(DropletLaunch { id, .. }) | Self::Incus { id, .. } => Some(Cow::Borrowed(id)),
            Self::Hostinger(held) => held.server.map(|id| Cow::Owned(id.to_string())),
        }
    }

    #[must_use]
    pub fn immutable_id(&self) -> Option<Cow<'_, str>> {
        match self {
            Self::Azure(held) => held.instance.as_deref().map(Cow::Borrowed),
            Self::Google(held) => held.instance.map(|id| Cow::Owned(id.to_string())),
            Self::Incus { instance, .. } => instance.as_deref().map(Cow::Borrowed),
            Self::Aws(_) | Self::Digitalocean(_) | Self::Hostinger(_) => self.id(),
        }
    }
}

// --- [ERRORS] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum AllocationError {
    #[error(transparent)]
    Rejected(VendorsError),
    #[error(transparent)]
    Unconfirmed(VendorsError),
}

impl From<AllocationError> for VendorsError {
    fn from(error: AllocationError) -> Self {
        match error {
            AllocationError::Rejected(error) | AllocationError::Unconfirmed(error) => error,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts<'_> {
    pub async fn instance(&self, capacity: &Capacity, id: &str) -> Result<Instance, VendorsError> { self.find_instance(capacity, id, true).await }

    pub async fn locate(&self, capacity: &Capacity, id: &str) -> Result<Instance, VendorsError> { self.find_instance(capacity, id, false).await }

    async fn find_instance(&self, capacity: &Capacity, id: &str, match_size: bool) -> Result<Instance, VendorsError> {
        let account = self.scope(capacity.credential_scope());
        let (instance, provider, region, zone) = match capacity {
            Capacity::Ssh(_) => return Err(VendorsError::Capacity { target: capacity.to_string(), reason: "SSH supplies its own address".to_owned() }),
            Capacity::Aws(spec) => (aws::observe(spec, id, account.aws(&spec.region, capacity).await?).await?, Provider::Aws, Some(spec.region.as_str()), None),
            Capacity::Azure(spec) => (azure::observe(spec, id, account.azure(capacity).await?).await?, Provider::Azure, Some(spec.region.as_str()), spec.zone.as_deref()),
            Capacity::Google(spec) => (google::observe(spec, id, account.google(capacity).await?).await?, Provider::Google, None, Some(spec.zone.as_str())),
            Capacity::Digitalocean(spec) =>
                (digitalocean::observe(id, account.token(zirbana_document::provider::digitalocean::CREDENTIAL, capacity)?).await?, Provider::Digitalocean, spec.region.as_deref(), None),
            Capacity::Hostinger(spec) => (hostinger::observe(spec, id, account.token(zirbana_document::provider::hostinger::CREDENTIAL, capacity)?).await?, Provider::Hostinger, None, None),
            Capacity::Incus(spec) => (account.incus(spec)?.observe(id).await?, Provider::Incus, None, None),
        };
        instance.matches(provider, capacity, match_size, region, zone)?;
        Ok(instance)
    }

    pub async fn allocate(&self, capacity: &Capacity, allocation: &Allocation<'_>, public_key: &str) -> Result<AllocationReceipt, AllocationError> {
        let account = self.scope(capacity.credential_scope());
        let &Allocation { name, identity, settings, .. } = allocation;
        let rejected = AllocationError::Rejected;
        let network = allocation.network(capacity).map_err(rejected)?;
        let forwarding = allocation.attachment.is_some_and(|attachment| attachment.forwarding);
        match (capacity, settings) {
            (Capacity::Aws(spec), Server::Ec2(launch)) =>
                aws::allocate(spec, launch, name, identity, public_key, network, account.aws(&spec.region, capacity).await.map_err(rejected)?).await.map(AllocationReceipt::Aws),
            (Capacity::Azure(spec), Server::VirtualMachine(launch)) =>
                azure::allocate(spec, launch, name, identity, public_key, network, forwarding, account.azure(capacity).await.map_err(rejected)?).await.map(AllocationReceipt::Azure),
            (Capacity::Google(spec), Server::Compute(launch)) =>
                google::allocate(spec, launch, name, identity, public_key, network, forwarding, account.google(capacity).await.map_err(rejected)?).await.map(AllocationReceipt::Google),
            (Capacity::Digitalocean(spec), Server::Droplet { image, vpc, subnet, ipv6 }) => {
                let region = spec.region.as_deref().filter(|region| !region.is_empty()).ok_or_else(|| rejected(mismatch(capacity, "a Droplet allocation needs a region")))?;
                let (vpc, subnet) = match network {
                    Some((network, segment)) if vpc.as_deref().is_none_or(|id| id.eq_ignore_ascii_case(network)) && subnet.as_deref().is_none_or(|id| id.eq_ignore_ascii_case(segment)) =>
                        (Some(network), Some(segment)),
                    Some(_) => return Err(rejected(mismatch(capacity, "the declared and observed DigitalOcean network IDs disagree"))),
                    None => (vpc.as_deref(), subnet.as_deref()),
                };
                let vpc = vpc.map(str::parse::<Uuid>).transpose().map_err(sdk(Provider::Digitalocean, "read the Droplet VPC UUID")).map_err(rejected)?;
                let subnet = subnet.map(str::parse::<Uuid>).transpose().map_err(sdk(Provider::Digitalocean, "read the Droplet subnet UUID")).map_err(rejected)?;
                let token = account.token(zirbana_document::provider::digitalocean::CREDENTIAL, capacity).map_err(rejected)?;
                digitalocean::create(&digitalocean::DropletCreate { name, ownership: &droplet_tag(identity), region, size: &spec.size, image, ssh_key: public_key, vpc, subnet, ipv6: *ipv6 }, token)
                    .await
                    .map(AllocationReceipt::Digitalocean)
            }
            (Capacity::Hostinger(spec), Server::Vps(launch)) => {
                let data_center = spec.data_center.ok_or_else(|| rejected(mismatch(capacity, "a VPS order needs a data center")))?;
                let token = account.token(zirbana_document::provider::hostinger::CREDENTIAL, capacity).map_err(rejected)?;
                crate::capacity::hostinger::purchase_price(spec, &launch.price, token).await.map_err(rejected)?;
                let setup = hostinger::VpsSetup {
                    template: launch.template,
                    data_center,
                    hostname: &hostinger::ownership_hostname(identity),
                    ssh_keys: &[public_key],
                    post_install_script: launch.post_install_script,
                };
                hostinger::VpsClient::connect(token).map_err(rejected)?.purchase(&launch.price, launch.payment_method, &setup).await.map(AllocationReceipt::Hostinger)
            }
            (Capacity::Incus(spec), Server::Incus(launch)) => {
                let id = incus_name(identity);
                let image = launch.remote.as_ref().map_or_else(|| incus::ImageSource::Local(&launch.image), |server| incus::ImageSource::SimpleStreams { server, alias: &launch.image });
                let acquired = account
                    .incus(spec)
                    .map_err(rejected)?
                    .create(&incus::InstanceCreate {
                        name: &id,
                        ownership: identity,
                        image,
                        profiles: (!launch.profiles.is_empty()).then_some(launch.profiles.as_slice()),
                        devices: BTreeMap::new(),
                        pool: launch.pool.as_deref(),
                        network: launch.network.as_deref(),
                        resources: incus::Limits { cpus: spec.cpus, memory_bytes: spec.memory_bytes },
                        cloud_init: Some(&cloud_init(&launch.user, public_key)),
                    })
                    .await?;
                Ok(AllocationReceipt::Incus { id, identity, instance: None, operation: Some(acquired) })
            }
            _ => Err(rejected(mismatch(capacity, "the machine provider and allocation settings disagree"))),
        }
    }

    pub async fn recover(&self, capacity: &Capacity, allocation: &Allocation<'_>, held: Option<&AllocationReceipt>) -> Result<Option<AllocationReceipt>, VendorsError> {
        let account = self.scope(capacity.credential_scope());
        let &Allocation { name, identity, settings, .. } = allocation;
        allocation.network(capacity)?;
        match (capacity, settings, held) {
            (Capacity::Aws(spec), Server::Ec2(_), None) => aws::recover(spec, identity, account.aws(&spec.region, capacity).await?).await.map(|receipt| receipt.map(AllocationReceipt::Aws)),
            (Capacity::Azure(spec), Server::VirtualMachine(launch), None) =>
                azure::recover(spec, launch, name, identity, account.azure(capacity).await?).await.map(|receipt| receipt.map(AllocationReceipt::Azure)),
            (Capacity::Azure(spec), Server::VirtualMachine(launch), Some(AllocationReceipt::Azure(held))) if held.instance.is_none() => {
                let observed = azure::recover(spec, launch, name, identity, account.azure(capacity).await?).await?;
                let instance = observed
                    .map(|found| found.id().eq_ignore_ascii_case(held.id()).then_some(found.instance).ok_or_else(|| mismatch(capacity, "Azure returned a different allocation resource ID")))
                    .transpose()?
                    .flatten();
                Ok(Some(AllocationReceipt::Azure(azure::Receipt { instance, ..held.clone() })))
            }
            (Capacity::Google(spec), Server::Compute(_), None) => google::recover(spec, name, identity, account.google(capacity).await?).await.map(|receipt| receipt.map(AllocationReceipt::Google)),
            (Capacity::Google(spec), Server::Compute(_), Some(AllocationReceipt::Google(held))) if held.instance.is_none() => {
                let observed = google::recover(spec, name, identity, account.google(capacity).await?).await?;
                let instance = observed
                    .map(|found| (found.id() == held.id()).then_some(found.instance).ok_or_else(|| mismatch(capacity, "Google Cloud returned a different allocation name")))
                    .transpose()?
                    .flatten();
                Ok(Some(AllocationReceipt::Google(google::Receipt { instance, ..held.clone() })))
            }
            (Capacity::Digitalocean(_), Server::Droplet { .. }, None) => {
                let token = account.token(zirbana_document::provider::digitalocean::CREDENTIAL, capacity)?;
                digitalocean::lookup(name, &droplet_tag(identity), token).await.map(|id| id.map(|id| AllocationReceipt::Digitalocean(DropletLaunch { id, action: None })))
            }
            (Capacity::Hostinger(_), Server::Vps(_), prior @ (None | Some(AllocationReceipt::Hostinger(_)))) => {
                let prior = prior.and_then(|receipt| match receipt {
                    AllocationReceipt::Hostinger(receipt) => Some(receipt),
                    _ => None,
                });
                let token = account.token(zirbana_document::provider::hostinger::CREDENTIAL, capacity)?;
                let client = hostinger::VpsClient::connect(token)?;
                let hostname = hostinger::ownership_hostname(identity);
                let known = prior.and_then(|receipt| receipt.order.as_ref()?.subscription_id.as_deref());
                let target = known.map_or(hostinger::PurchaseIdentity::Hostname(&hostname), hostinger::PurchaseIdentity::Subscription);
                let server = match prior.and_then(|receipt| receipt.server) {
                    Some(id) => Some(id),
                    None => client.recover(target).await?,
                };
                Ok(match (prior, server) {
                    (None, None) => None,
                    (None, server @ Some(_)) => Some(AllocationReceipt::Hostinger(hostinger::PurchaseReceipt { order: None, server, pending_payment: false })),
                    (Some(held), None) => Some(AllocationReceipt::Hostinger(held.clone())),
                    (Some(held), server @ Some(_)) => Some(AllocationReceipt::Hostinger(hostinger::PurchaseReceipt { server, pending_payment: false, ..held.clone() })),
                })
            }
            (Capacity::Incus(spec), Server::Incus(_), None | Some(AllocationReceipt::Incus { instance: None, .. })) => {
                let client = account.incus(spec)?;
                let id = incus_name(identity);
                let native = match client.recover(&id, identity).await? {
                    Some(name) => Some(client.observe(&name).await?.id),
                    None => None,
                };
                let operation = match held {
                    Some(AllocationReceipt::Incus { id: prior, operation, .. }) if prior == &id => *operation,
                    Some(_) => return Err(mismatch(capacity, "Incus returned a different allocation instance name")),
                    None => None,
                };
                Ok((held.is_some() || native.is_some()).then_some(AllocationReceipt::Incus { id, identity, instance: native, operation }))
            }
            (Capacity::Aws(_), Server::Ec2(_), Some(held @ AllocationReceipt::Aws(_)))
            | (Capacity::Azure(_), Server::VirtualMachine(_), Some(held @ AllocationReceipt::Azure(_)))
            | (Capacity::Google(_), Server::Compute(_), Some(held @ AllocationReceipt::Google(_)))
            | (Capacity::Digitalocean(_), Server::Droplet { .. }, Some(held @ AllocationReceipt::Digitalocean(_)))
            | (Capacity::Incus(_), Server::Incus(_), Some(held @ AllocationReceipt::Incus { .. })) => Ok(Some(held.clone())),
            _ => Err(mismatch(capacity, "the machine provider, allocation settings and stored receipt disagree")),
        }
    }

    async fn allocation_ready(&self, capacity: &Capacity, receipt: &AllocationReceipt) -> Result<bool, VendorsError> {
        let account = self.scope(capacity.credential_scope());
        match (capacity, receipt) {
            (Capacity::Aws(_), AllocationReceipt::Aws(_)) => Ok(true),
            (Capacity::Azure(spec), AllocationReceipt::Azure(held)) => azure::ready(spec, held, account.azure(capacity).await?).await,
            (Capacity::Google(spec), AllocationReceipt::Google(held)) => google::ready_allocation(spec, held, account.google(capacity).await?).await,
            (Capacity::Digitalocean(_), AllocationReceipt::Digitalocean(held)) => match held.action {
                Some(action) => digitalocean::launch(&held.id, action, account.token(zirbana_document::provider::digitalocean::CREDENTIAL, capacity)?).await,
                None => Ok(true),
            },
            (Capacity::Hostinger(_), AllocationReceipt::Hostinger(held)) => Ok(held.server.is_some()),
            (Capacity::Incus(spec), AllocationReceipt::Incus { id, identity, operation, .. }) => {
                let client = account.incus(spec)?;
                let state = match operation {
                    Some(operation) => lifecycle::Completion::from_incus(client.operation(*operation).await?, operation.id)?,
                    None => lifecycle::Completion::Expired,
                };
                match state {
                    lifecycle::Completion::Pending => Ok(false),
                    lifecycle::Completion::Finished | lifecycle::Completion::Expired => client.recover(id, *identity).await.map(|server| server.is_some()),
                }
            }
            _ => Err(mismatch(capacity, "the machine provider and allocation receipt disagree")),
        }
    }

    pub async fn allocated(&self, capacity: &Capacity, receipt: &AllocationReceipt) -> Result<Option<Instance>, VendorsError> {
        let ready = self.allocation_ready(capacity, receipt).await?;
        match receipt.id().filter(|_| ready) {
            Some(id) => match self.instance(capacity, &id).await {
                Err(VendorsError::MissingInstance { provider, id: missing }) if Some(provider) == Provider::for_capacity(capacity) && id.as_ref() == missing => Ok(None),
                Ok(observed) if receipt.immutable_id().is_some_and(|held| held != observed.id) => Err(mismatch(capacity, "the immutable instance ID differs from the allocation receipt")),
                observed => observed.map(Some),
            },
            None => Ok(None),
        }
    }
}

const ALLOCATION_LABEL: &str = "allocation";

fn droplet_tag(identity: Uuid) -> String { format!("{ALLOCATION_LABEL}:{identity}") }

fn incus_name(identity: Uuid) -> String { format!("vm-{}", identity.simple()) }

pub(self) fn cloud_init(user: &UserName, public_key: &str) -> String {
    let settings = serde_json::json!({
        "disable_root": user != &UserName::default(),
        "users": [{
            "name": user.as_ref(),
            "lock_passwd": true,
            "sudo": "ALL=(ALL) NOPASSWD:ALL",
            "ssh_authorized_keys": [public_key]
        }]
    });
    format!("#cloud-config\n{settings}\n")
}

fn mismatch(capacity: &Capacity, reason: &str) -> VendorsError { VendorsError::Capacity { target: capacity.to_string(), reason: reason.to_owned() } }

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod assets;
pub mod aws;
pub mod azure;
pub mod digitalocean;
pub mod google;
pub mod hostinger;
pub mod incus;
pub mod lifecycle;
