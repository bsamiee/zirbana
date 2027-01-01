use core::net::IpAddr;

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
use zirbana_compute::machines::{self, AddressScope, DiskDisposition, DiskRetention, Launch, MachineOrder, Size};
use zirbana_compute::offers::{DiskOrder, Offering, Order};
use zirbana_costs::{Partial, prices::Price};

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

#[derive(Debug)]
pub(crate) struct SubnetAttachment {
    pub(crate) network: Option<String> = None,
    pub(crate) subnet: Option<String> = None,
    pub(crate) ipv6: Option<AddressScope> = None,
    pub(crate) forwards: bool = false,
    pub(crate) public_ip: Option<bool> = None,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub(crate) async fn offering(&self, machine: &Machine, environment: &Environment, at: Timestamp) -> Result<Option<Offering>, AccountError> {
        let Some(order) = machine_order(machine, SubnetAttachment { public_ip: assigned(machine, environment), .. }) else { return Ok(None) };
        Ok(Some(self.compute(&machine.capacity, None).await?.compute().offering(&order, at).await?))
    }

    pub(crate) async fn asset_price(&self, asset: Asset<'_>, environment: &Environment, at: Timestamp) -> Result<Option<Partial<Price>>, AccountError> {
        let is_ordered = !matches!(asset.origin(), Origin::Existing(_));
        let order = match asset {
            Asset::Address(assets::ReservedAddress { family: assets::AddressFamily::Ipv4, .. }) if asset.attachment().is_some() => Some(Order::PublicAddress),
            Asset::Address(_) | Asset::Disk(_) | Asset::Snapshot(_) | Asset::Image(_) => order(asset),
        };
        let Some((site, order)) = environment.asset_site(asset).filter(|_| is_ordered).zip(order) else { return Ok(None) };
        Ok(Some(self.account(site.scope, &site.machine.capacity, None).await?.compute().quote(&order, at).await?.estimate.await))
    }
}

pub(crate) fn terms<'stated>(machine: &'stated Machine, environment: &Environment) -> (&'stated Capacity, Option<&'stated BootDisk>, Option<bool>, Option<bool>) {
    (&machine.capacity, machine.boot.as_ref(), machine.connection.private, assigned(machine, environment))
}

pub(crate) fn machine_order(machine: &Machine, attachment: SubnetAttachment) -> Option<MachineOrder> {
    let boot = machine.boot.as_ref().map_or_default(|boot| machines::BootDisk { bytes: Some(boot.size.0), kind: boot.kind.as_ref().map(kind) });
    Some(MachineOrder { size: size(&machine.capacity)?, boot, launch: machine.server().and_then(|login| launch(&machine.capacity, &login, attachment)) })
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

pub(crate) fn launch(capacity: &Capacity, login: &ServerConnection, joined: SubnetAttachment) -> Option<Box<dyn Launch>> {
    let text = |name: &Option<ProviderName>| name.as_ref().map(ToString::to_string);
    let texts = |names: &[ProviderName]| names.iter().map(ToString::to_string).collect::<Vec<_>>();
    Some(match capacity {
        Capacity::Aws(aws::Ec2 { launch: Some(aws::Launch { ami, subnet, security_groups, ssh_key, public_ip }), .. }) => Box::new(machines::aws::Launch {
            image: ami.to_string(),
            subnet: joined.subnet.or_else(|| text(subnet)),
            public_ip: public_ip.or((login.private == Some(false)).then_some(true)).or(joined.public_ip),
            security_groups: texts(security_groups),
            ssh_key: text(ssh_key),
        }),
        Capacity::Azure(azure::VirtualMachine { launch: Some(azure::Launch { image, network_interface, security }), .. }) => {
            let image = match image {
                azure::Image::Id(id) => machines::azure::Image::Id(id.to_string()),
                azure::Image::Marketplace { publisher, offer, sku, version } =>
                    machines::azure::Image::Marketplace { publisher: publisher.to_string(), offer: offer.to_string(), sku: sku.to_string(), version: version.to_string() },
            };
            let security = security.map(|security| match security {
                azure::Security::Standard => machines::azure::Security::Standard,
                azure::Security::TrustedLaunch => machines::azure::Security::TrustedLaunch { secure_boot: true },
            });
            let interface = match network_interface {
                Some(id) => machines::azure::Interface::Existing(id.to_string()),
                None => machines::azure::Interface::New { public_ip: login.private != Some(true) },
            };
            Box::new(machines::azure::Launch { image, interface, subnet: joined.subnet, ip_forwarding: joined.forwards, security })
        }
        Capacity::Digitalocean(digitalocean::Droplet { launch: Some(digitalocean::Launch { image, vpc, subnet, ipv6 }), .. }) =>
            Box::new(machines::digitalocean::Launch { image: image.to_string(), vpc: joined.network.or_else(|| text(vpc)), subnet: joined.subnet.or_else(|| text(subnet)), ipv6: *ipv6 }),
        Capacity::Google(google::Compute { launch: Some(google::Launch { image, network, subnetwork, external_ip }), .. }) => Box::new(machines::google::Launch {
            image: image.to_string(),
            network: joined.network.or_else(|| text(network)),
            subnetwork: joined.subnet.or_else(|| text(subnetwork)),
            external_ip: *external_ip,
            ipv6: joined.ipv6,
            ip_forwarding: joined.forwards,
        }),
        Capacity::Hostinger(hostinger::Vps { order: Some(hostinger::Order { price, template, payment_method, post_install_script }), .. }) =>
            Box::new(machines::hostinger::Launch { price: price.to_string(), template: *template, payment_method: *payment_method, post_install_script: *post_install_script }),
        Capacity::Incus(incus::Machine { launch: Some(incus::Launch { image, remote, network, profiles }), .. }) => Box::new(machines::incus::Launch {
            image: image.to_string(),
            remote: remote.as_ref().map(|server| server.as_ref().clone()),
            profiles: (!profiles.is_empty()).then(|| texts(profiles)),
            network: text(network),
            ..
        }),
        Capacity::Ssh(_) | Capacity::Aws(_) | Capacity::Azure(_) | Capacity::Digitalocean(_) | Capacity::Google(_) | Capacity::Hostinger(_) | Capacity::Incus(_) => return None,
    })
}

pub(crate) fn provider(capacity: &Capacity) -> Option<Provider> { capacity.provider_scope().map(|scope| supplier(scope.account).0) }

pub(crate) const fn retention(storage: StorageDisposition) -> DiskDisposition {
    let boot = match storage {
        StorageDisposition::Retain => DiskRetention::Retain,
        StorageDisposition::Delete => DiskRetention::Delete,
    };
    DiskDisposition { boot, .. }
}

fn assigned(machine: &Machine, environment: &Environment) -> Option<bool> {
    let (_, subnet) = environment.subnets_for(machine).find(|(network, _)| network.origin == Origin::Create)?;
    machine.server().filter(|login| login.private == Some(true)).map(|_| subnet.nat.is_none())
}
