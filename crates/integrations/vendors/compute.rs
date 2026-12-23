use core::fmt;
use core::net::IpAddr;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::BTreeMap;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::local::UserName;
use zirbana::machine::{Capacity, Server};

use crate::account::{Accounts, Provider};
use crate::capacity::Hardware;
use crate::errors::{VendorsError, sdk};
use crate::network::Attachment;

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

#[derive(Clone, Copy)]
struct LaunchContext<'input> {
    name: &'input str,
    identity: Uuid,
    public_key: &'input str,
    attachment: Option<(&'input str, &'input str)>,
    forwarding: bool,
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
    Aws(Ec2Allocation),
    Azure(AzureReceipt),
    Google(GoogleReceipt),
    Digitalocean(DropletLaunch),
    Hostinger(hostinger::PurchaseReceipt),
    Incus { id: String, identity: Uuid, instance: Option<String>, operation: Option<incus::OperationId> },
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub async fn droplet_by_tag(&self, name: &str, ownership: &str) -> Result<Option<String>, VendorsError> { digitalocean::lookup(name, ownership, &self.digitalocean(name)?).await }

    pub async fn instance(&self, capacity: &Capacity, id: &str) -> Result<Instance, VendorsError> { self.find_instance(capacity, id, true).await }

    pub async fn locate(&self, capacity: &Capacity, id: &str) -> Result<Instance, VendorsError> { self.find_instance(capacity, id, false).await }

    async fn find_instance(&self, capacity: &Capacity, id: &str, match_size: bool) -> Result<Instance, VendorsError> {
        let account = self.scope(capacity.credential_scope());
        let (instance, provider, region, zone) = match capacity {
            Capacity::Ssh(_) => return Err(VendorsError::Capacity { target: capacity.to_string(), reason: "SSH supplies its own address".to_owned() }),
            Capacity::Aws(spec) => (aws::observe(spec, id, account.aws(&spec.region, capacity).await?).await?, Provider::Aws, Some(spec.region.as_str()), None),
            Capacity::Azure(spec) => (azure::observe(spec, id, account.azure(capacity).await?).await?, Provider::Azure, Some(spec.region.as_str()), spec.zone.as_deref()),
            Capacity::Google(spec) => (google::observe(spec, id, account.google(capacity).await?).await?, Provider::Google, None, Some(spec.zone.as_str())),
            Capacity::Digitalocean(spec) => (digitalocean::observe(id, &account.digitalocean(capacity)?).await?, Provider::Digitalocean, spec.region.as_deref(), None),
            Capacity::Hostinger(spec) =>
                (account.hostinger(capacity)?.observe(id.parse().map_err(sdk(Provider::Hostinger, "decode VPS identity"))?, spec.data_center).await?, Provider::Hostinger, None, None),
            Capacity::Incus(spec) => (account.incus(spec)?.observe(id).await?, Provider::Incus, None, None),
        };
        instance.matches(provider, capacity, match_size, region, zone)?;
        Ok(instance)
    }

    pub async fn allocate(&self, capacity: &Capacity, allocation: &Allocation<'_>, public_key: &str) -> Result<AllocationReceipt, VendorsError> {
        let account = self.scope(capacity.credential_scope());
        let &Allocation { name, identity, settings, .. } = allocation;
        let network = allocation.network(capacity)?;
        let forwarding = allocation.attachment.is_some_and(|attachment| attachment.forwarding);
        let launch_context = LaunchContext { name, identity, public_key, attachment: network, forwarding };
        match (capacity, settings) {
            (Capacity::Aws(spec), Server::Ec2(launch)) =>
                aws::allocate(spec, launch, name, identity, public_key, network, account.aws(&spec.region, capacity).await?).await.map(AllocationReceipt::Aws),
            (Capacity::Azure(spec), Server::VirtualMachine(launch)) => azure::allocate(spec, launch, launch_context, account.azure(capacity).await?).await.map(AllocationReceipt::Azure),
            (Capacity::Google(spec), Server::Compute(launch)) => google::allocate(spec, launch, launch_context, account.google(capacity).await?).await.map(AllocationReceipt::Google),
            (Capacity::Digitalocean(spec), Server::Droplet { image, vpc, subnet, ipv6 }) => {
                let region = spec.region.as_deref().filter(|region| !region.is_empty()).ok_or_else(|| mismatch(capacity, "a Droplet allocation needs a region"))?;
                let (vpc, subnet) = match network {
                    Some((network, segment)) if vpc.as_deref().is_none_or(|id| id.eq_ignore_ascii_case(network)) && subnet.as_deref().is_none_or(|id| id.eq_ignore_ascii_case(segment)) =>
                        (Some(network), Some(segment)),
                    Some(_) => return Err(mismatch(capacity, "the declared and observed DigitalOcean network IDs disagree")),
                    None => (vpc.as_deref(), subnet.as_deref()),
                };
                let vpc = vpc.map(str::parse::<Uuid>).transpose().map_err(sdk(Provider::Digitalocean, "read the Droplet VPC UUID"))?;
                let subnet = subnet.map(str::parse::<Uuid>).transpose().map_err(sdk(Provider::Digitalocean, "read the Droplet subnet UUID"))?;
                let token = &account.digitalocean(capacity)?;
                digitalocean::create(&digitalocean::DropletCreate { name, ownership: &droplet_tag(identity), region, size: &spec.size, image, ssh_key: public_key, vpc, subnet, ipv6: *ipv6 }, token)
                    .await
                    .map(AllocationReceipt::Digitalocean)
            }
            (Capacity::Hostinger(spec), Server::Vps(launch)) => {
                let hostname = hostinger::ownership_hostname(identity);
                let keys = [public_key];
                let setup = vps_setup(capacity, spec, launch, &hostname, &keys)?;
                let client = account.hostinger(capacity)?;
                crate::capacity::hostinger::purchase_price(spec, &launch.price, &client).await?;
                client.purchase(&launch.price, launch.payment_method, &setup, identity).await.map(AllocationReceipt::Hostinger)
            }
            (Capacity::Incus(spec), Server::Incus(launch)) => {
                let id = incus_name(identity);
                let image =
                    launch.remote.as_ref().map_or_else(|| incus::ImageSource::Local(&launch.image), |server| incus::ImageSource::SimpleStreams { server: server.as_ref(), alias: &launch.image });
                let acquired = account
                    .incus(spec)?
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
            _ => Err(mismatch(capacity, "the machine provider and allocation settings disagree")),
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
                let (instance, operation) = match azure::recover(spec, launch, name, identity, account.azure(capacity).await?).await? {
                    Some(found) if found.id().eq_ignore_ascii_case(held.id()) => (found.instance, held.operation.clone().or(found.operation)),
                    Some(_) => return Err(mismatch(capacity, "Azure returned a different allocation resource ID")),
                    None => (None, held.operation.clone()),
                };
                Ok(Some(AllocationReceipt::Azure(AzureReceipt { operation, instance, ..held.clone() })))
            }
            (Capacity::Google(spec), Server::Compute(_), None) => google::recover(spec, name, identity, account.google(capacity).await?).await.map(|receipt| receipt.map(AllocationReceipt::Google)),
            (Capacity::Google(spec), Server::Compute(_), Some(AllocationReceipt::Google(held))) if held.instance.is_none() => {
                let (instance, operation) = match google::recover(spec, name, identity, account.google(capacity).await?).await? {
                    Some(found) if found.id() == held.id() => (found.instance, held.operation.clone().or(found.operation)),
                    Some(_) => return Err(mismatch(capacity, "Google Cloud returned a different allocation name")),
                    None => (None, held.operation.clone()),
                };
                Ok(Some(AllocationReceipt::Google(GoogleReceipt { operation, instance, ..held.clone() })))
            }
            (Capacity::Digitalocean(_), Server::Droplet { .. }, None) => {
                let token = &account.digitalocean(capacity)?;
                digitalocean::lookup(name, &droplet_tag(identity), token).await.map(|id| id.map(|id| AllocationReceipt::Digitalocean(DropletLaunch { id, action: None })))
            }
            (Capacity::Hostinger(_), Server::Vps(_), prior @ (None | Some(AllocationReceipt::Hostinger(_)))) => {
                let prior = prior.and_then(|receipt| match receipt {
                    AllocationReceipt::Hostinger(receipt) => Some(receipt),
                    _ => None,
                });
                let () = prior
                    .and_then(|receipt| receipt.attempt)
                    .is_none_or(|prior| prior == identity)
                    .then_some(())
                    .ok_or_else(|| mismatch(capacity, "the purchase receipt belongs to another allocation"))?;
                account.hostinger(capacity)?.purchase_status(identity, prior).await.map(|receipt| receipt.map(AllocationReceipt::Hostinger))
            }
            (Capacity::Incus(spec), Server::Incus(_), None | Some(AllocationReceipt::Incus { .. })) => {
                let id = incus_name(identity);
                let (known, operation) = match held {
                    None => (false, None),
                    Some(AllocationReceipt::Incus { id: prior, identity: owner, instance, operation }) if prior == &id && *owner == identity => (instance.is_some(), *operation),
                    Some(_) => return Err(mismatch(capacity, "the Incus receipt belongs to another allocation")),
                };
                if known {
                    Ok(held.cloned())
                } else {
                    let client = account.incus(spec)?;
                    let native = match client.recover(&id, identity).await? {
                        Some(instance) => match client.observe(&instance).await {
                            Ok(observed) => Some(observed.id),
                            Err(VendorsError::MissingInstance { provider: Provider::Incus, id: missing }) if missing == instance => None,
                            Err(error) => return Err(error),
                        },
                        None => None,
                    };
                    Ok((held.is_some() || native.is_some()).then_some(AllocationReceipt::Incus { id, identity, instance: native, operation }))
                }
            }
            (Capacity::Aws(_), Server::Ec2(_), Some(held @ AllocationReceipt::Aws(_)))
            | (Capacity::Azure(_), Server::VirtualMachine(_), Some(held @ AllocationReceipt::Azure(_)))
            | (Capacity::Google(_), Server::Compute(_), Some(held @ AllocationReceipt::Google(_)))
            | (Capacity::Digitalocean(_), Server::Droplet { .. }, Some(held @ AllocationReceipt::Digitalocean(_))) => Ok(Some(held.clone())),
            _ => Err(mismatch(capacity, "the machine provider, allocation settings and stored receipt disagree")),
        }
    }

    pub async fn finish_setup(&self, capacity: &Capacity, allocation: &Allocation<'_>, receipt: &AllocationReceipt, public_key: &str) -> Result<Option<AllocationReceipt>, VendorsError> {
        let (Capacity::Hostinger(spec), Server::Vps(launch), AllocationReceipt::Hostinger(prior)) = (capacity, allocation.settings, receipt) else { return Ok(None) };
        let attempt = allocation.identity;
        let () = prior.attempt.is_none_or(|held| held == attempt).then_some(()).ok_or_else(|| mismatch(capacity, "the purchase receipt belongs to another allocation"))?;
        let hostname = hostinger::ownership_hostname(attempt);
        let keys = [public_key];
        let setup = vps_setup(capacity, spec, launch, &hostname, &keys)?;
        self.scope(capacity.credential_scope())
            .hostinger(capacity)?
            .finish_setup(attempt, prior, &setup)
            .await
            .map(|accepted| accepted.filter(|candidate| candidate != prior).map(AllocationReceipt::Hostinger))
    }

    async fn allocation_ready(&self, capacity: &Capacity, receipt: &AllocationReceipt) -> Result<bool, VendorsError> {
        let account = self.scope(capacity.credential_scope());
        match (capacity, receipt) {
            (Capacity::Aws(_), AllocationReceipt::Aws(_)) => Ok(true),
            (Capacity::Azure(spec), AllocationReceipt::Azure(held)) => azure::ready(spec, held, account.azure(capacity).await?).await,
            (Capacity::Google(spec), AllocationReceipt::Google(held)) => google::ready_allocation(spec, held, account.google(capacity).await?).await,
            (Capacity::Digitalocean(_), AllocationReceipt::Digitalocean(held)) => match held.action {
                Some(action) => digitalocean::launch(&held.id, action, &account.digitalocean(capacity)?).await,
                None => Ok(true),
            },
            (Capacity::Hostinger(_), AllocationReceipt::Hostinger(held)) => Ok(held.server.is_some() && !held.pending_payment),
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
        let same_id = |left: &str, right: &str| match capacity {
            Capacity::Azure(_) => left.eq_ignore_ascii_case(right),
            _ => left == right,
        };
        let ready = self.allocation_ready(capacity, receipt).await?;
        match receipt.id().filter(|_| ready) {
            Some(id) => match self.instance(capacity, &id).await {
                Err(VendorsError::MissingInstance { provider, id: missing }) if Some(provider) == Provider::for_capacity(capacity) && same_id(id.as_ref(), &missing) => Ok(None),
                Ok(observed) if receipt.immutable_id().is_some_and(|held| !same_id(held.as_ref(), &observed.id)) =>
                    Err(mismatch(capacity, "the immutable instance ID differs from the allocation receipt")),
                observed => observed.map(Some),
            },
            None => Ok(None),
        }
    }
}

const ALLOCATION_LABEL: &str = "allocation";

fn droplet_tag(identity: Uuid) -> String { format!("{ALLOCATION_LABEL}:{identity}") }

fn incus_name(identity: Uuid) -> String { format!("vm-{}", identity.simple()) }

fn cloud_init(user: &UserName, public_key: &str) -> String {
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

fn vps_setup<'input>(
    capacity: &Capacity,
    spec: &zirbana::provider::hostinger::Vps,
    launch: &zirbana::provider::hostinger::Launch,
    hostname: &'input str,
    ssh_keys: &'input [&'input str],
) -> Result<hostinger::VpsSetup<'input>, VendorsError> {
    let data_center = spec.data_center.ok_or_else(|| mismatch(capacity, "a VPS order needs a data center"))?;
    Ok(hostinger::VpsSetup { template: launch.template, data_center, hostname, ssh_keys, post_install_script: launch.post_install_script })
}

fn mismatch(capacity: &Capacity, reason: &str) -> VendorsError { VendorsError::Capacity { target: capacity.to_string(), reason: reason.to_owned() } }

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod assets;
mod aws;
mod azure;
mod digitalocean;
pub use aws::assets::Ec2AssetReceipt;
pub use aws::{Ec2Allocation, Ec2Change};
pub use azure::AzureReceipt;
pub use digitalocean::DigitalOceanAction;
pub use google::GoogleReceipt;

pub use crate::azure::AzureOperation;
pub(crate) mod google;
pub mod hostinger;
pub mod incus;
pub mod lifecycle;
