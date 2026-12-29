use core::net::IpAddr;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana::environment::Environment;
use zirbana::machine::assets::{self, Asset};
use zirbana::machine::{BootDisk, Capacity, ServerConnection, StorageDisposition};
use zirbana::names::VariableName;
use zirbana::provider::{ProviderName, aws, azure, digitalocean, google, hostinger, incus};
use zirbana::reference::Origin;
use zirbana_accounts::Provider;
use zirbana_compute::addresses::{Address, AddressFamily};
use zirbana_compute::disks::{self, Attachment, Disk, DiskKind, Snapshot};
use zirbana_compute::machines::{self, DiskDisposition, DiskRetention, Launch, Size};
use zirbana_compute::{offers::Offering, quotas::Order};
use zirbana_costs::prices::Estimate;

use super::{AccountError, Accounts, providers::Place};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::From, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum AssetDetails {
    Disk(Disk),
    Snapshot(Snapshot),
    Address(Address),
    Image(disks::Image),
}

impl AssetDetails {
    pub(crate) fn attachments(&self) -> &[Attachment] {
        match self {
            Self::Disk(disk) => &disk.attached,
            Self::Address(address) => &address.assigned,
            Self::Snapshot(_) | Self::Image(_) => &[],
        }
    }

    pub(crate) const fn ip(&self) -> Option<IpAddr> {
        match self {
            Self::Address(address) => address.ip,
            Self::Disk(_) | Self::Snapshot(_) | Self::Image(_) => None,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub(crate) async fn offering(&self, capacity: &Capacity, at: Timestamp) -> Result<Option<Offering>, AccountError> {
        let Some(size) = size(capacity) else { return Ok(None) };
        let account = self.compute(capacity, None).await?;
        Ok(Some(account.compute().offering(&size, at).await?))
    }

    pub(crate) async fn asset_price(&self, asset: Asset<'_>, environment: &Environment, at: Timestamp) -> Result<Option<Estimate>, AccountError> {
        let is_ordered = !matches!(asset.origin(), Origin::Existing(_));
        let Some((capacity, credential)) = site(asset, environment).filter(|_| is_ordered) else { return Ok(None) };
        let stated = match asset {
            Asset::Disk(disk) => disk.kind.as_ref().map(kind),
            Asset::Snapshot(_) | Asset::Image(_) | Asset::Address(_) => None,
        };
        let order = match asset {
            Asset::Disk(disk) => disk.size.map(|size| Order::Disk(disks::Request { bytes: size.0, kind: stated.as_ref(), snapshot: None })),
            Asset::Snapshot(_) => Some(Order::Snapshot),
            Asset::Image(_) => Some(Order::Image),
            Asset::Address(address) => Some(Order::Address(match address.family {
                assets::AddressFamily::Ipv4 => AddressFamily::Ipv4,
                assets::AddressFamily::Ipv6 => AddressFamily::Ipv6(None),
            })),
        };
        let Some(order) = order else { return Ok(None) };
        Ok(Some(self.scope(credential).placed(capacity, None, None, None).await?.compute().estimate(order, at).await?))
    }

    pub(crate) async fn boot_price(&self, capacity: &Capacity, boot: Option<&BootDisk>, at: Timestamp) -> Result<Option<Estimate>, AccountError> {
        let Some(_) = size(capacity) else { return Ok(None) };
        let (account, kind) = (self.compute(capacity, None).await?, boot.and_then(|boot| boot.kind.as_ref()).map(kind));
        let catalog = account.compute();
        match catalog.boot_disk(machines::BootDisk { bytes: boot.map(|boot| boot.size.0), kind: kind.as_ref() }) {
            None => Ok(None),
            Some(Err(reason)) => Ok(Some(Estimate::default().warn([reason.to_owned()]))),
            Some(Ok(order)) => Ok(Some(catalog.estimate(order, at).await?)),
        }
    }
}

pub(crate) fn site<'stated>(asset: Asset<'stated>, environment: &'stated Environment) -> Option<(&'stated Capacity, Option<&'stated VariableName>)> {
    let source = asset.dependency().filter(|_| asset.machine().is_none());
    let placed = source.map_or(Some(asset), |source| environment.assets().find(|held| held.address() == source))?;
    let machine = placed.machine()?;
    let capacity = &environment.machines.iter().find(|held| held.id == *machine)?.capacity;
    Some((capacity, placed.credential_scope().or_else(|| capacity.credential_scope())))
}

pub(crate) fn size(capacity: &Capacity) -> Option<Size> {
    let name = match capacity {
        Capacity::Ssh(_) => return None,
        Capacity::Incus(spec) => return Some(Size::Limits { cpus: spec.cpus, memory_bytes: spec.memory.map(|size| size.0) }),
        Capacity::Aws(spec) => &spec.instance_type,
        Capacity::Azure(spec) => &spec.size,
        Capacity::Digitalocean(spec) => &spec.size,
        Capacity::Google(spec) => &spec.machine_type,
        Capacity::Hostinger(spec) => &spec.plan,
    };
    Some(Size::Named(name.to_string()))
}

pub(crate) fn kind(kind: &assets::DiskKind) -> DiskKind { DiskKind { name: kind.name.to_string(), iops: kind.iops, throughput: kind.throughput } }

pub(crate) fn launch(capacity: &Capacity, login: &ServerConnection) -> Option<Box<dyn Launch>> {
    let user = login.user.to_string();
    let text = |name: &Option<ProviderName>| name.as_ref().map(ToString::to_string);
    let texts = |names: &[ProviderName]| names.iter().map(ToString::to_string).collect::<Vec<_>>();
    Some(match capacity {
        Capacity::Aws(aws::Ec2 { launch: Some(aws::Launch { ami, subnet, security_groups, ssh_key, public_ip }), .. }) => Box::new(machines::aws::Launch {
            image: ami.to_string(),
            subnet: text(subnet),
            security_groups: texts(security_groups),
            ssh_key: text(ssh_key),
            public_ip: public_ip.or((login.private == Some(false)).then_some(true)),
            user,
        }),
        Capacity::Azure(azure::VirtualMachine { launch: Some(azure::Launch { image, network_interface, security }), .. }) => Box::new(machines::azure::Launch {
            image: match image {
                azure::Image::Id(id) => machines::azure::Image::Id(id.to_string()),
                azure::Image::Marketplace { publisher, offer, sku, version } =>
                    machines::azure::Image::Marketplace { publisher: publisher.to_string(), offer: offer.to_string(), sku: sku.to_string(), version: version.to_string() },
            },
            network_interface: text(network_interface),
            private: login.private == Some(true),
            security: security.map(|security| match security {
                azure::Security::Standard => machines::azure::Security::Standard,
                azure::Security::TrustedLaunch => machines::azure::Security::TrustedLaunch { secure_boot: true },
            }),
            user,
        }),
        Capacity::Digitalocean(digitalocean::Droplet { launch: Some(digitalocean::Launch { image, vpc, subnet, ipv6 }), .. }) =>
            Box::new(machines::digitalocean::Launch { image: image.to_string(), vpc: text(vpc), subnet: text(subnet), ipv6: *ipv6, user }),
        Capacity::Google(google::Compute { launch: Some(google::Launch { image, network, subnetwork, external_ip }), .. }) =>
            Box::new(machines::google::Launch { image: image.to_string(), network: text(network), subnetwork: text(subnetwork), external_ip: *external_ip, user }),
        Capacity::Hostinger(hostinger::Vps { order: Some(hostinger::Order { price, template, payment_method, post_install_script }), .. }) =>
            Box::new(machines::hostinger::Launch { price: price.to_string(), template: *template, payment_method: *payment_method, post_install_script: *post_install_script }),
        Capacity::Incus(incus::Machine { launch: Some(incus::Launch { image, remote, network, profiles }), .. }) => Box::new(machines::incus::Launch {
            image: image.to_string(),
            remote: remote.as_ref().map(|server| server.as_ref().clone()),
            network: text(network),
            profiles: (!profiles.is_empty()).then(|| texts(profiles)),
            user,
        }),
        Capacity::Ssh(_) | Capacity::Aws(_) | Capacity::Azure(_) | Capacity::Digitalocean(_) | Capacity::Google(_) | Capacity::Hostinger(_) | Capacity::Incus(_) => return None,
    })
}

pub(crate) fn provider(capacity: &Capacity) -> Option<Provider> { Place::of_capacity(capacity, None).map(Place::provider) }

pub(crate) fn capabilities(capacity: &Capacity) -> Option<machines::Capabilities> {
    use zirbana_accounts::{Kind, aws, azure, digitalocean, google, incus};
    use zirbana_compute::machines::{Machine, hostinger};

    Some(match capacity {
        Capacity::Ssh(_) => return None,
        Capacity::Aws(_) => <Machine as Kind<aws::Account>>::capabilities(),
        Capacity::Azure(_) => <Machine as Kind<azure::Subscription>>::capabilities(),
        Capacity::Digitalocean(_) => <Machine as Kind<digitalocean::Team>>::capabilities(),
        Capacity::Google(_) => <Machine as Kind<google::Project>>::capabilities(),
        Capacity::Hostinger(_) => <Machine as Kind<hostinger::Account>>::capabilities(),
        Capacity::Incus(_) => <Machine as Kind<incus::Project>>::capabilities(),
    })
}

pub(crate) const fn retention(storage: StorageDisposition) -> DiskDisposition {
    match storage {
        StorageDisposition::Retain => DiskDisposition { boot: DiskRetention::Retain, data: DiskRetention::Retain },
        StorageDisposition::Delete => DiskDisposition { boot: DiskRetention::Delete, data: DiskRetention::Retain },
    }
}
