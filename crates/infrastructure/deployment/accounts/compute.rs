use core::net::IpAddr;
use std::borrow::Cow;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana::environment::Environment;
use zirbana::machine::assets::{self, Asset};
use zirbana::machine::{BootDisk, Capacity, Machine, ServerConnection, StorageDisposition};
use zirbana::provider::{ProviderName, aws, azure, digitalocean, google, hostinger, incus};
use zirbana::reference::Origin;
use zirbana_accounts::Provider;
use zirbana_compute::addresses::{Address, AddressFamily};
use zirbana_compute::attachments::Attachment;
use zirbana_compute::disks::{self, Disk, Snapshot};
use zirbana_compute::hardware::DiskKind;
use zirbana_compute::machines::{self, DiskDisposition, DiskRetention, Launch, Size};
use zirbana_compute::offers::{DiskOrder, MachineOrder, Offering, Order};
use zirbana_costs::prices::Estimate;

use super::{AccountError, Accounts, credentials::supplier};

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
            Self::Address(address) => &address.attached,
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
    pub(crate) async fn offering(&self, machine: &Machine, environment: &Environment, at: Timestamp) -> Result<Option<Offering>, AccountError> {
        let Some(size) = size(&machine.capacity) else { return Ok(None) };
        let account = self.compute(&machine.capacity, None).await?;
        let kind = machine.boot.as_ref().and_then(|boot| boot.kind.as_ref()).map(kind);
        let boot = machines::BootDisk { bytes: machine.boot.as_ref().map(|boot| boot.size.0), kind: kind.as_ref() };
        let launch = machine.server().and_then(|login| launch(&addressed(machine, environment), &login));
        Ok(Some(account.compute().offering(&MachineOrder { size: &size, boot, launch: launch.as_deref(), .. }, at).await?))
    }

    pub(crate) async fn asset_price(&self, asset: Asset<'_>, environment: &Environment, at: Timestamp) -> Result<Option<Estimate>, AccountError> {
        let is_ordered = !matches!(asset.origin(), Origin::Existing(_));
        let Some((site, order)) = environment.asset_site(asset).filter(|_| is_ordered).zip(order(asset)) else { return Ok(None) };
        let order = match order {
            Order::Address(AddressFamily::Ipv4) if asset.attachment().is_some() => Order::PublicAddress,
            order => order,
        };
        Ok(Some(self.account(site.scope, &site.machine.capacity, None).await?.compute().estimate(&order, at).await?))
    }
}

pub(crate) fn terms<'stated>(machine: &'stated Machine, environment: &Environment) -> (Cow<'stated, Capacity>, Option<&'stated BootDisk>, Option<bool>) {
    (addressed(machine, environment), machine.boot.as_ref(), machine.connection.private)
}

fn addressed<'stated>(machine: &'stated Machine, environment: &Environment) -> Cow<'stated, Capacity> {
    let follows_subnet = machine.server().is_some_and(|login| login.private == Some(true));
    let joined = environment.subnets_for(&machine.id).find(|(network, _)| follows_subnet && !matches!(network.origin, Origin::Existing(_)));
    match (&machine.capacity, joined) {
        (Capacity::Aws(server @ aws::Ec2 { launch: Some(launch @ aws::Launch { public_ip: None, .. }), .. }), Some((_, subnet))) => {
            let launch = aws::Launch { public_ip: Some(subnet.nat.is_none()), ..launch.clone() };
            Cow::Owned(Capacity::Aws(aws::Ec2 { launch: Some(launch), ..server.clone() }))
        }
        (capacity, _) => Cow::Borrowed(capacity),
    }
}

pub(crate) fn order(asset: Asset<'_>) -> Option<Order<'static>> {
    Some(match asset {
        Asset::Disk(disk) => Order::Disk(DiskOrder { bytes: disk.size?.0, kind: disk.kind.as_ref().map(kind), .. }),
        Asset::Snapshot(_) => Order::Snapshot,
        Asset::Image(_) => Order::Image,
        Asset::Address(address) => Order::Address(family(address.family)),
    })
}

pub(crate) const fn family(family: assets::AddressFamily) -> AddressFamily<'static> {
    match family {
        assets::AddressFamily::Ipv4 => AddressFamily::Ipv4,
        assets::AddressFamily::Ipv6 => AddressFamily::Ipv6(None),
    }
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
    let text = |name: &Option<ProviderName>| name.as_ref().map(ToString::to_string);
    let texts = |names: &[ProviderName]| names.iter().map(ToString::to_string).collect::<Vec<_>>();
    Some(match capacity {
        Capacity::Aws(aws::Ec2 { launch: Some(aws::Launch { ami, subnet, security_groups, ssh_key, public_ip }), .. }) => Box::new(machines::aws::Launch {
            image: ami.to_string(),
            subnet: text(subnet),
            security_groups: texts(security_groups),
            ssh_key: text(ssh_key),
            public_ip: public_ip.or((login.private == Some(false)).then_some(true)),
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
        }),
        Capacity::Digitalocean(digitalocean::Droplet { launch: Some(digitalocean::Launch { image, vpc, subnet, ipv6 }), .. }) =>
            Box::new(machines::digitalocean::Launch { image: image.to_string(), vpc: text(vpc), subnet: text(subnet), ipv6: *ipv6 }),
        Capacity::Google(google::Compute { launch: Some(google::Launch { image, network, subnetwork, external_ip }), .. }) =>
            Box::new(machines::google::Launch { image: image.to_string(), network: text(network), subnetwork: text(subnetwork), external_ip: *external_ip }),
        Capacity::Hostinger(hostinger::Vps { order: Some(hostinger::Order { price, template, payment_method, post_install_script }), .. }) =>
            Box::new(machines::hostinger::Launch { price: price.to_string(), template: *template, payment_method: *payment_method, post_install_script: *post_install_script }),
        Capacity::Incus(incus::Machine { launch: Some(incus::Launch { image, remote, network, profiles }), .. }) => Box::new(machines::incus::Launch {
            image: image.to_string(),
            remote: remote.as_ref().map(|server| server.as_ref().clone()),
            network: text(network),
            profiles: (!profiles.is_empty()).then(|| texts(profiles)),
        }),
        Capacity::Ssh(_) | Capacity::Aws(_) | Capacity::Azure(_) | Capacity::Digitalocean(_) | Capacity::Google(_) | Capacity::Hostinger(_) | Capacity::Incus(_) => return None,
    })
}

pub(crate) fn provider(capacity: &Capacity) -> Option<Provider> { capacity.provider_scope().map(|scope| supplier(scope.location).0) }

pub(crate) const fn retention(storage: StorageDisposition) -> DiskDisposition {
    match storage {
        StorageDisposition::Retain => DiskDisposition { boot: DiskRetention::Retain, data: DiskRetention::Retain },
        StorageDisposition::Delete => DiskDisposition { boot: DiskRetention::Delete, data: DiskRetention::Retain },
    }
}
