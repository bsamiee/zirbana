use core::{fmt, net::IpAddr, num::NonZero};
use std::error::Report;

use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana::environment::Environment;
use zirbana::machine::{BootDisk, Capacity, ServerConnection, StorageDisposition, assets};
use zirbana::names::VariableName;
use zirbana::provider::{ProviderName, aws, azure, digitalocean, google, hostinger, incus};
use zirbana::reference::Origin;
use zirbana_accounts::{Provider, ProviderError};
use zirbana_compute::addresses::Address;
use zirbana_compute::disks::{self, Attachment, Disk, DiskKind, Snapshot};
use zirbana_compute::machines::{self, DiskDisposition, DiskRetention, Launch, Size};
use zirbana_compute::offers::Offer;
use zirbana_compute::quotas::{Order, Quota, Reservation};
use zirbana_costs::prices::Price;

use super::{AccountError, Accounts, providers::Place};
use crate::inventory::each;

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

#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Offering {
    #[serde(flatten)]
    pub offer: Offer,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub quotas: Vec<Quota>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<Reservation>")]
    pub reservations: Vec<Reservation>,
}

impl fmt::Display for Offering {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", self.offer)?;
        self.quotas.iter().try_for_each(|quota| write!(out, ", {quota}"))?;
        self.reservations.iter().try_for_each(|held| write!(out, ", {held}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub(crate) async fn offering(&self, capacity: &Capacity, at: Timestamp) -> Result<Option<Offering>, AccountError> {
        let Some(size) = size(capacity) else { return Ok(None) };
        let account = self.compute(capacity, None).await?;
        let catalog = account.compute();
        let (offer, quotas, reservations) = tokio::join!(catalog.offer(&size, at), catalog.quotas(Order::Machine(&size), at), catalog.reservations(&size, at));
        let unread = |subject: &str, error: &ProviderError| format!("{subject} could not be read: {}", Report::new(error));
        let (quotas, uncounted): (Vec<_>, Vec<_>) = quotas.unwrap_or_else(|error| vec![Err(error)]).into_iter().partition_result();
        let (reservations, unreserved) = reservations.map_or_else(|error| (Vec::new(), Some(unread("reservations", &error))), |held| (held, None));
        let offer = offer?;
        Ok(Some(Offering { offer: Offer { notes: offer.notes.into_iter().chain(uncounted.iter().map(|error| unread("quotas", error))).chain(unreserved).collect(), ..offer }, quotas, reservations }))
    }

    pub(crate) async fn disk_prices<'stated>(
        &self,
        environment: &'stated Environment,
        at: Timestamp,
        bound: NonZero<usize>,
    ) -> Vec<(&'stated assets::Disk, Option<&'stated VariableName>, Result<Option<Price>, AccountError>)> {
        each(sized_disks(environment), bound, async |(disk, bytes, capacity)| {
            let credential = disk.credential.as_ref().or_else(|| capacity.credential_scope());
            let price = async {
                let account = self.scope(credential).placed(capacity, None, None, None).await?;
                Ok(account.compute().disk_price(disk.kind.as_ref().map(kind).as_ref(), bytes, at).await?)
            };
            (disk, credential, price.await)
        })
        .await
    }

    pub(crate) async fn boot_price(&self, capacity: &Capacity, boot: &BootDisk, at: Timestamp) -> Result<Option<Price>, AccountError> {
        match (capacity, boot.kind.as_ref().map(kind)) {
            (Capacity::Aws(_) | Capacity::Google(_), disk) | (Capacity::Azure(_), disk @ Some(_)) =>
                Ok(self.compute(capacity, None).await?.compute().disk_price(disk.as_ref(), boot.size.0, at).await?),
            _ => Ok(None),
        }
    }
}

pub(crate) fn sized_disks(environment: &Environment) -> impl Iterator<Item = (&assets::Disk, NonZero<u64>, &Capacity)> {
    let ordered = environment.disks.iter().filter(|disk| !matches!(disk.origin, Origin::Existing(_)));
    ordered.filter_map(move |disk| Some((disk, disk.size?.0, &environment.machines.iter().find(|machine| machine.id == disk.on)?.capacity)))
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

pub(crate) fn provider(capacity: &Capacity) -> Option<Provider> { Place::of_capacity(capacity, None).map(|place| place.provider()) }

pub(crate) const fn retention(storage: StorageDisposition) -> DiskDisposition {
    match storage {
        StorageDisposition::Retain => DiskDisposition { boot: DiskRetention::Retain, data: DiskRetention::Retain },
        StorageDisposition::Delete => DiskDisposition { boot: DiskRetention::Delete, data: DiskRetention::Retain },
    }
}
