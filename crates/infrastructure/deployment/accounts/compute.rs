use core::fmt;

use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana::machine::{Capacity, DiskPlacement, Server, StorageDisposition};
use zirbana::provider::azure::Image;
use zirbana_accounts::{Location, Provider, Resource, Supplier, aws, azure, digitalocean, google, incus};
use zirbana_compute::addresses::Address;
use zirbana_compute::disks::{Attachment, Disk, Snapshot};
use zirbana_compute::images;
use zirbana_compute::machines::{self, DiskDisposition, DiskRetention, Launch, Machine, Size, hostinger};
use zirbana_compute::offers::{Catalog, Offer};
use zirbana_compute::quotas::{Quota, Reservation};

use super::{AccountError, Accounts};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone)]
pub(crate) enum ComputeAccount {
    Aws(Box<aws::Account>),
    Azure(azure::Subscription),
    Digitalocean(digitalocean::Team),
    Google(google::Project),
    Hostinger(hostinger::Account),
    Incus(incus::Project),
}

impl ComputeAccount {
    pub(crate) const fn machines(&self) -> &dyn Supplier<Machine> {
        match self {
            Self::Aws(scope) => &**scope,
            Self::Azure(scope) => scope,
            Self::Digitalocean(scope) => scope,
            Self::Google(scope) => scope,
            Self::Hostinger(scope) => scope,
            Self::Incus(scope) => scope,
        }
    }

    pub(crate) fn storage<T: Resource>(&self) -> Result<&dyn Supplier<T>, AccountError>
    where
        aws::Account: Supplier<T>,
        azure::Subscription: Supplier<T>,
        digitalocean::Team: Supplier<T>,
        google::Project: Supplier<T>,
        incus::Project: Supplier<T>,
    {
        match self {
            Self::Aws(scope) => Ok(&**scope),
            Self::Azure(scope) => Ok(scope),
            Self::Digitalocean(scope) => Ok(scope),
            Self::Google(scope) => Ok(scope),
            Self::Incus(scope) => Ok(scope),
            Self::Hostinger(_) => Err(self.without("independent storage or images")),
        }
    }

    pub(crate) fn addresses(&self) -> Result<&dyn Supplier<Address>, AccountError> {
        match self {
            Self::Aws(scope) => Ok(&**scope),
            Self::Azure(scope) => Ok(scope),
            Self::Digitalocean(scope) => Ok(scope),
            Self::Google(scope) => Ok(scope),
            Self::Hostinger(_) | Self::Incus(_) => Err(self.without("independent addresses")),
        }
    }

    const fn catalog(&self) -> &dyn Catalog {
        match self {
            Self::Aws(scope) => &**scope,
            Self::Azure(scope) => scope,
            Self::Digitalocean(scope) => scope,
            Self::Google(scope) => scope,
            Self::Hostinger(scope) => scope,
            Self::Incus(scope) => scope,
        }
    }

    fn without(&self, missing: &'static str) -> AccountError { AccountError::Unavailable { target: self.machines().provider().to_string(), missing } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub(crate) async fn compute(&self, capacity: &Capacity, server: Option<&Server>) -> Result<ComputeAccount, AccountError> {
        self.scope(capacity.credential_scope()).placed(capacity, placement(capacity, server)).await
    }

    pub(crate) async fn placed(&self, capacity: &Capacity, placement: Option<DiskPlacement>) -> Result<ComputeAccount, AccountError> {
        let (group, pool) = match placement {
            Some(DiskPlacement::ResourceGroup(group)) => (Some(group), None),
            Some(DiskPlacement::StoragePool(pool)) => (None, Some(pool)),
            None => (None, None),
        };
        let at = |region: &str, zone: Option<&str>| Location { region: Some(region.to_owned()), zone: zone.map(str::to_owned) };
        Ok(match capacity {
            Capacity::Ssh(_) => return Err(AccountError::Unavailable { target: capacity.to_string(), missing: "a provider account" }),
            Capacity::Aws(spec) => ComputeAccount::Aws(Box::new(aws::Account::new(&self.aws(&spec.region, capacity).await?, at(&spec.region, spec.zone.as_deref())))),
            Capacity::Azure(spec) =>
                ComputeAccount::Azure(azure::Subscription { client: self.azure(capacity)?, id: spec.subscription.clone(), group, location: at(&spec.region, spec.zone.as_deref()) }),
            Capacity::Digitalocean(spec) => ComputeAccount::Digitalocean(digitalocean::Team::new(self.digitalocean(capacity)?, spec.region.clone())),
            Capacity::Google(spec) =>
                ComputeAccount::Google(google::Project { client: self.google(capacity)?, id: spec.project.clone(), location: Location { region: None, zone: Some(spec.zone.clone()) } }),
            Capacity::Hostinger(spec) => ComputeAccount::Hostinger(hostinger::Account::new(self.hostinger(capacity)?, spec.data_center)),
            Capacity::Incus(spec) => ComputeAccount::Incus(incus::Project::new(self.incus(spec)?, pool)),
        })
    }

    pub(crate) async fn offering(&self, capacity: &Capacity, at: Timestamp) -> Result<Option<Offering>, AccountError> {
        let Some(size) = size(capacity) else { return Ok(None) };
        let account = self.compute(capacity, None).await?;
        let catalog = account.catalog();
        let (offer, quotas, reservations) = tokio::join!(catalog.offer(&size, at), catalog.quotas(&size, at), catalog.reservations(&size, at));
        let unread = |subject: &str, error: &zirbana_accounts::ProviderError| format!("{subject} could not be read: {error}");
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

pub(crate) fn placement(capacity: &Capacity, server: Option<&Server>) -> Option<DiskPlacement> {
    match (capacity, server) {
        (_, Some(Server::VirtualMachine(settings))) => Some(DiskPlacement::ResourceGroup(settings.resource_group.clone())),
        (Capacity::Azure(_), Some(Server::Existing { id, .. })) =>
            id.split('/').tuple_windows().find_map(|(part, group)| part.eq_ignore_ascii_case("resourceGroups").then(|| DiskPlacement::ResourceGroup(group.to_owned()))),
        (_, Some(Server::Incus(settings))) => settings.pool.clone().map(DiskPlacement::StoragePool),
        _ => None,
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

pub(crate) fn launch(server: &Server) -> Option<Launch> {
    match server {
        Server::Existing { .. } => None,
        Server::Ec2(settings) => Some(
            machines::aws::Launch {
                image: settings.ami.clone(),
                subnet: settings.subnet.clone(),
                security_groups: settings.security_groups.clone(),
                ssh_key: settings.ssh_key.clone(),
                public_ip: settings.public_ip,
                user: settings.user.to_string(),
            }
            .into(),
        ),
        Server::VirtualMachine(settings) => Some(
            machines::azure::Launch {
                image: match &settings.image {
                    Image::Id(id) => machines::azure::Image::Id(id.clone()),
                    Image::Marketplace { publisher, offer, sku, version } =>
                        machines::azure::Image::Marketplace { publisher: publisher.clone(), offer: offer.clone(), sku: sku.clone(), version: version.clone() },
                },
                network_interface: settings.network_interface.clone(),
                private: settings.private,
                user: settings.user.to_string(),
            }
            .into(),
        ),
        Server::Droplet { image, vpc, subnet, ipv6 } => Some(machines::digitalocean::Launch { image: image.clone(), vpc: vpc.clone(), subnet: subnet.clone(), ipv6: *ipv6 }.into()),
        Server::Compute(settings) => Some(
            machines::google::Launch {
                image: settings.image.clone(),
                network: settings.network.clone(),
                subnetwork: settings.subnetwork.clone(),
                external_ip: settings.external_ip,
                user: settings.user.to_string(),
            }
            .into(),
        ),
        Server::Vps(settings) =>
            Some(hostinger::Launch { price: settings.price.clone(), template: settings.template, payment_method: settings.payment_method, post_install_script: settings.post_install_script }.into()),
        Server::Incus(settings) => Some(
            machines::incus::Launch {
                image: settings.image.clone(),
                remote: settings.remote.as_ref().map(|address| address.as_ref().clone()),
                network: settings.network.clone(),
                profiles: (!settings.profiles.is_empty()).then(|| settings.profiles.clone()),
                user: settings.user.to_string(),
            }
            .into(),
        ),
    }
}

pub(crate) const fn provider(capacity: &Capacity) -> Option<Provider> {
    match capacity {
        Capacity::Ssh(_) => None,
        Capacity::Aws(_) => Some(Provider::Aws),
        Capacity::Azure(_) => Some(Provider::Azure),
        Capacity::Google(_) => Some(Provider::Google),
        Capacity::Digitalocean(_) => Some(Provider::Digitalocean),
        Capacity::Hostinger(_) => Some(Provider::Hostinger),
        Capacity::Incus(_) => Some(Provider::Incus),
    }
}

pub(crate) const fn is_ordered(capacity: &Capacity) -> bool { matches!(capacity, Capacity::Hostinger(_)) }

pub(crate) const fn deletes_boot_disk(capacity: &Capacity) -> bool { matches!(capacity, Capacity::Digitalocean(_) | Capacity::Incus(_)) }

pub(crate) const fn retention(storage: StorageDisposition) -> DiskDisposition {
    DiskDisposition::uniform(match storage {
        StorageDisposition::Retain => DiskRetention::Retain,
        StorageDisposition::Delete => DiskRetention::Delete,
    })
}
