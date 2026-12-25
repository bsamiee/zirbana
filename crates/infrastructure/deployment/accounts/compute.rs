use core::fmt;
use core::net::IpAddr;
use core::num::NonZero;
use std::error::Report;

use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana::environment::Environment;
use zirbana::machine::{Capacity, ServerConnection, StorageDisposition, assets};
use zirbana::provider::{ProviderName, aws, azure, digitalocean, google, incus};
use zirbana::reference::Origin;
use zirbana_accounts::{Provider, ProviderError};
use zirbana_compute::addresses::Address;
use zirbana_compute::disks::{Attachment, Disk, DiskKind, Snapshot};
use zirbana_compute::images;
use zirbana_compute::machines::{self, DiskDisposition, DiskRetention, Launch, Size};
use zirbana_compute::offers::Offer;
use zirbana_compute::quotas::{Order, Quota, Reservation};
use zirbana_costs::prices::Price;

use super::providers::Place;
use super::{AccountError, Accounts};
use crate::inventory::each;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::From)]
#[serde(rename_all = "camelCase")]
pub enum AssetDetails {
    Disk(Disk),
    Snapshot(Snapshot),
    Address(Address),
    Image(images::Image),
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

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Offering {
    #[serde(flatten)]
    pub offer: Offer,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub quotas: Vec<Quota>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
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
        let catalog = account.stock();
        let (offer, quotas, reservations) = tokio::join!(catalog.offer(&size, at), catalog.quotas(Order::Machine(&size), at), catalog.reservations(&size, at));
        let unread = |subject: &str, error: &ProviderError| format!("{subject} could not be read: {}", Report::new(error));
        let (quotas, uncounted): (Vec<_>, Vec<_>) = quotas.unwrap_or_else(|error| vec![Err(error)]).into_iter().partition_result();
        let (reservations, unreserved) = reservations.map_or_else(|error| (Vec::new(), Some(unread("reservations", &error))), |held| (held, None));
        let offer = offer?;
        Ok(Some(Offering { offer: Offer { notes: offer.notes.into_iter().chain(uncounted.iter().map(|error| unread("quotas", error))).chain(unreserved).collect(), ..offer }, quotas, reservations }))
    }

    pub(crate) async fn disk_prices<'stated>(&self, environment: &'stated Environment, at: Timestamp, bound: NonZero<usize>) -> Vec<(&'stated assets::Disk, Result<Option<Price>, AccountError>)> {
        let ordered = environment.disks.iter().filter(|disk| !matches!(disk.origin, Origin::Existing(_)));
        let sized = ordered.filter_map(|disk| Some((disk, disk.size?.0, &environment.machines.iter().find(|machine| machine.id == disk.on)?.capacity)));
        each(sized, bound, async |(disk, bytes, capacity)| {
            let price = async {
                let account = self.scope(disk.credential.as_ref().or_else(|| capacity.credential_scope())).placed(capacity, None, None).await?;
                Ok(account.stock().disk_price(kind(disk).as_ref(), bytes, at).await?)
            };
            (disk, price.await)
        })
        .await
    }
}

pub(crate) fn size(capacity: &Capacity) -> Option<Size> {
    match capacity {
        Capacity::Ssh(_) => None,
        Capacity::Aws(spec) => Some(Size::Named(spec.instance_type.to_string())),
        Capacity::Azure(spec) => Some(Size::Named(spec.size.to_string())),
        Capacity::Digitalocean(spec) => Some(Size::Named(spec.size.to_string())),
        Capacity::Google(spec) => Some(Size::Named(spec.machine_type.to_string())),
        Capacity::Hostinger(spec) => Some(Size::Named(spec.plan.to_string())),
        Capacity::Incus(spec) => Some(Size::Limits { cpus: spec.cpus, memory_bytes: spec.memory.map(|size| size.0) }),
    }
}

pub(crate) fn kind(disk: &assets::Disk) -> Option<DiskKind> { disk.kind.as_ref().map(|kind| DiskKind { name: kind.name.to_string(), iops: kind.iops, throughput: kind.throughput }) }

pub(crate) fn launch(capacity: &Capacity, login: &ServerConnection) -> Option<Box<dyn Launch>> {
    let user = login.user.to_string();
    let text = |name: &Option<ProviderName>| name.as_ref().map(ToString::to_string);
    let texts = |names: &[ProviderName]| names.iter().map(ToString::to_string).collect::<Vec<_>>();
    Some(match capacity {
        Capacity::Ssh(_) => return None,
        Capacity::Aws(spec) => {
            let aws::Launch { ami, subnet, security_groups, ssh_key, public_ip } = spec.launch.as_ref()?;
            Box::new(machines::aws::Launch {
                image: ami.to_string(),
                subnet: text(subnet),
                security_groups: texts(security_groups),
                ssh_key: text(ssh_key),
                public_ip: public_ip.or((login.private == Some(false)).then_some(true)),
                user,
            })
        }
        Capacity::Azure(spec) => {
            let azure::Launch { image, network_interface, security } = spec.launch.as_ref()?;
            let image = match image {
                azure::Image::Id(id) => machines::azure::Image::Id(id.to_string()),
                azure::Image::Marketplace { publisher, offer, sku, version } =>
                    machines::azure::Image::Marketplace { publisher: publisher.to_string(), offer: offer.to_string(), sku: sku.to_string(), version: version.to_string() },
            };
            let security = security.map(|security| match security {
                azure::Security::Standard => machines::azure::Security::Standard,
                azure::Security::TrustedLaunch => machines::azure::Security::TrustedLaunch { secure_boot: true },
            });
            Box::new(machines::azure::Launch { image, network_interface: text(network_interface), private: login.private == Some(true), security, user })
        }
        Capacity::Digitalocean(spec) => {
            let digitalocean::Launch { image, vpc, subnet, ipv6 } = spec.launch.as_ref()?;
            Box::new(machines::digitalocean::Launch { image: image.to_string(), vpc: text(vpc), subnet: text(subnet), ipv6: *ipv6, user })
        }
        Capacity::Google(spec) => {
            let google::Launch { image, network, subnetwork, external_ip } = spec.launch.as_ref()?;
            Box::new(machines::google::Launch { image: image.to_string(), network: text(network), subnetwork: text(subnetwork), external_ip: *external_ip, user })
        }
        Capacity::Hostinger(spec) => {
            let order = spec.order.as_ref()?;
            Box::new(machines::hostinger::Launch { price: order.price.to_string(), template: order.template, payment_method: order.payment_method, post_install_script: order.post_install_script })
        }
        Capacity::Incus(spec) => {
            let incus::Launch { image, remote, network, profiles } = spec.launch.as_ref()?;
            let remote = remote.as_ref().map(|server| server.as_ref().clone());
            Box::new(machines::incus::Launch { image: image.to_string(), remote, network: text(network), profiles: (!profiles.is_empty()).then(|| texts(profiles)), user })
        }
    })
}

pub(crate) fn provider(capacity: &Capacity) -> Option<Provider> { Place::of_capacity(capacity, None).map(|place| place.provider()) }

pub(crate) const fn is_ordered(capacity: &Capacity) -> bool { matches!(capacity, Capacity::Hostinger(_)) }

pub(crate) const fn retention(storage: StorageDisposition) -> DiskDisposition {
    let boot = match storage {
        StorageDisposition::Retain => DiskRetention::Retain,
        StorageDisposition::Delete => DiskRetention::Delete,
    };
    DiskDisposition { boot, data: DiskRetention::Retain }
}
