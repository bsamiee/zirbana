use core::fmt;
use core::net::IpAddr;
use std::error::Report;

use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana::machine::{Capacity, ServerConnection, StorageDisposition};
use zirbana::provider::azure::Image;
use zirbana_accounts::{Provider, ProviderError};
use zirbana_compute::addresses::Address;
use zirbana_compute::disks::{Attachment, Disk, Snapshot};
use zirbana_compute::images;
use zirbana_compute::machines::{self, DiskDisposition, DiskRetention, Launch, Size, hostinger};
use zirbana_compute::offers::Offer;
use zirbana_compute::quotas::{Quota, Reservation};

use super::providers::Place;
use super::{AccountError, Accounts};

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
        let (offer, quotas, reservations) = tokio::join!(catalog.offer(&size, at), catalog.quotas(&size, at), catalog.reservations(&size, at));
        let unread = |subject: &str, error: &ProviderError| format!("{subject} could not be read: {}", Report::new(error));
        let (quotas, uncounted): (Vec<_>, Vec<_>) = quotas.unwrap_or_else(|error| vec![Err(error)]).into_iter().partition_result();
        let (reservations, unreserved) = reservations.map_or_else(|error| (Vec::new(), Some(unread("reservations", &error))), |held| (held, None));
        let offer = offer?;
        Ok(Some(Offering {
            offer: Offer { warnings: offer.warnings.into_iter().chain(uncounted.iter().map(|error| unread("quotas", error))).chain(unreserved).collect(), ..offer },
            quotas,
            reservations,
        }))
    }
}

pub(crate) fn size(capacity: &Capacity) -> Option<Size> {
    match capacity {
        Capacity::Ssh(_) => None,
        Capacity::Aws(spec) => Some(Size::Named(spec.instance_type.clone())),
        Capacity::Azure(spec) => Some(Size::Named(spec.size.clone())),
        Capacity::Digitalocean(spec) => Some(Size::Named(spec.size.clone())),
        Capacity::Google(spec) => Some(Size::Named(spec.machine_type.clone())),
        Capacity::Hostinger(spec) => Some(Size::Named(spec.plan.clone())),
        Capacity::Incus(spec) => Some(Size::Limits { cpus: spec.cpus, memory_bytes: spec.memory_bytes }),
    }
}

pub(crate) fn launch(capacity: &Capacity, login: &ServerConnection) -> Option<Launch> {
    let user = login.user.to_string();
    Some(match capacity {
        Capacity::Ssh(_) => return None,
        Capacity::Aws(spec) => machines::aws::Launch {
            image: spec.ami.clone()?,
            subnet: spec.subnet.clone(),
            security_groups: spec.security_groups.clone(),
            ssh_key: spec.ssh_key.clone(),
            public_ip: spec.public_ip.or((!login.private).then_some(true)),
            user,
        }
        .into(),
        Capacity::Azure(spec) => machines::azure::Launch {
            image: match spec.image.as_ref()? {
                Image::Id(id) => machines::azure::Image::Id(id.clone()),
                Image::Marketplace { publisher, offer, sku, version } =>
                    machines::azure::Image::Marketplace { publisher: publisher.clone(), offer: offer.clone(), sku: sku.clone(), version: version.clone() },
            },
            network_interface: spec.network_interface.clone(),
            private: login.private,
            security: None,
            user,
        }
        .into(),
        Capacity::Digitalocean(spec) => machines::digitalocean::Launch { image: spec.image.clone()?, vpc: spec.vpc.clone(), subnet: spec.subnet.clone(), ipv6: spec.ipv6, user }.into(),
        Capacity::Google(spec) =>
            machines::google::Launch { image: spec.image.clone()?, network: spec.network.clone(), subnetwork: spec.subnetwork.clone(), external_ip: spec.external_ip, user }.into(),
        Capacity::Hostinger(spec) => {
            let order = spec.order.as_ref()?;
            hostinger::Launch { price: order.price.clone(), template: order.template, payment_method: order.payment_method, post_install_script: order.post_install_script }.into()
        }
        Capacity::Incus(spec) => machines::incus::Launch {
            image: spec.image.clone()?,
            remote: spec.remote.as_ref().map(|address| address.as_ref().clone()),
            network: spec.network.clone(),
            profiles: (!spec.profiles.is_empty()).then(|| spec.profiles.clone()),
            user,
        }
        .into(),
    })
}

pub(crate) fn provider(capacity: &Capacity) -> Option<Provider> { Place::of_capacity(capacity, None).map(|place| place.provider()) }

pub(crate) const fn is_ordered(capacity: &Capacity) -> bool { matches!(capacity, Capacity::Hostinger(_)) }

pub(crate) const fn deletes_boot_disk(capacity: &Capacity) -> bool { matches!(capacity, Capacity::Digitalocean(_) | Capacity::Hostinger(_) | Capacity::Incus(_)) }

pub(crate) const fn retention(storage: StorageDisposition) -> DiskDisposition {
    DiskDisposition::uniform(match storage {
        StorageDisposition::Retain => DiskRetention::Retain,
        StorageDisposition::Delete => DiskRetention::Delete,
    })
}
