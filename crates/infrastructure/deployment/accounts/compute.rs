use core::num::NonZero;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::machine::{Capacity, DiskPlacement, DiskSlot, Server, StorageDisposition};
use zirbana::names::VariableName;
use zirbana::provider::azure::Image;
use zirbana_accounts::{Progress, Provider};
use zirbana_compute::addresses::{Address, AddressFamily, Addresses};
use zirbana_compute::disks::{Attachment, Disk, Disks, Slot};
use zirbana_compute::images::Images;
use zirbana_compute::machines::{DiskRetention, Launch, MachineIdentity, Machines, aws, azure, digitalocean, google, hostinger, incus};
use zirbana_compute::offers::Offer;
use zirbana_compute::{Found, Identity, Lookup, Operation, Submitted, addresses, disks, images, is_same, offers};

use super::{AccountError, Accounts};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AssetDetails {
    Disk(Disk),
    Snapshot,
    Address(Address),
    Image,
}

impl AssetDetails {
    #[must_use]
    pub fn attachments(&self) -> Option<&[Attachment]> {
        match self {
            Self::Disk(disk) => Some(&disk.attached),
            Self::Address(address) => Some(&address.assigned),
            Self::Snapshot | Self::Image => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AssetKind {
    Disk,
    Snapshot,
    Address,
    Image,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum AssetChange<'asset> {
    CreateDisk { bytes: NonZero<u64>, snapshot: Option<&'asset Identity> },
    AdoptDisk { disk: &'asset Identity },
    GrowDisk { disk: &'asset Identity, bytes: NonZero<u64>, owner: Option<Uuid> },
    AttachDisk { disk: &'asset Identity, machine: MachineIdentity<'asset>, slot: Option<&'asset DiskSlot>, owner: Option<Uuid> },
    DetachDisk { disk: &'asset Identity, machine: MachineIdentity<'asset>, interface: Option<&'asset str>, owner: Option<Uuid> },
    CreateSnapshot { disk: &'asset Identity, owner: Option<Uuid> },
    CreateAddress { family: AddressFamily, machine: Option<MachineIdentity<'asset>> },
    AssignAddress { address: &'asset Identity, machine: MachineIdentity<'asset>, interface: Option<&'asset str> },
    UnassignAddress { address: &'asset Identity, machine: MachineIdentity<'asset>, interface: Option<&'asset str> },
    CreateImage { machine: MachineIdentity<'asset> },
}

#[derive(Debug)]
pub(crate) struct Assets<'definition> {
    pub(crate) accounts: Accounts,
    pub(crate) capacity: &'definition Capacity,
    pub(crate) placement: Option<DiskPlacement>,
}

impl Assets<'_> {
    pub(crate) fn is_same(&self, left: &str, right: &str) -> bool { provider(self.capacity).map_or(left == right, |provider| is_same(provider, left, right)) }

    pub(crate) async fn read(&self, kind: AssetKind, lookup: Lookup<'_>, disk: Option<&Identity>, machine: Option<MachineIdentity<'_>>) -> Result<Option<Found<AssetDetails>>, AccountError> {
        Ok(match kind {
            AssetKind::Disk => self.disks().await?.read(lookup).await?.map(|found| described(found, AssetDetails::Disk)),
            AssetKind::Snapshot => self.disks().await?.read_snapshot(disk, lookup).await?.map(|found| described(found, |()| AssetDetails::Snapshot)),
            AssetKind::Address => self.addresses().await?.read(lookup).await?.map(|found| described(found, AssetDetails::Address)),
            AssetKind::Image => self.images().await?.read(lookup, machine).await?.map(|found| described(found, |()| AssetDetails::Image)),
        })
    }

    pub(crate) async fn change(&self, change: AssetChange<'_>, request: Uuid) -> Result<Submitted, AccountError> {
        Ok(match change {
            AssetChange::CreateDisk { bytes, snapshot } => self.disks().await?.create(bytes, snapshot, request).await,
            AssetChange::AdoptDisk { disk } => self.disks().await?.adopt(disk, request).await,
            AssetChange::GrowDisk { disk, bytes, owner } => self.disks().await?.grow(disk, bytes, owner, request).await,
            AssetChange::AttachDisk { disk, machine, slot, owner } => {
                let slot = slot.map(|slot| match slot {
                    DiskSlot::Device(name) => Slot::Device(name.clone()),
                    DiskSlot::Lun(index) => Slot::Lun(*index),
                });
                self.disks().await?.attach(disk, machine, slot.as_ref(), owner, request).await
            }
            AssetChange::DetachDisk { disk, machine, interface, owner } => self.disks().await?.detach(disk, machine, interface, owner, request).await,
            AssetChange::CreateSnapshot { disk, owner } => self.disks().await?.create_snapshot(disk, owner, request).await,
            AssetChange::CreateAddress { family, machine } => self.addresses().await?.create(family, machine, request).await,
            AssetChange::AssignAddress { address, machine, interface } => self.addresses().await?.assign(address, machine, interface, request).await,
            AssetChange::UnassignAddress { address, machine, interface } => self.addresses().await?.unassign(address, machine, interface, request).await,
            AssetChange::CreateImage { machine } => self.images().await?.create(machine, request).await,
        }?)
    }

    pub(crate) async fn status(&self, kind: AssetKind, operation: &Operation) -> Result<Progress, AccountError> {
        Ok(match kind {
            AssetKind::Disk | AssetKind::Snapshot => self.disks().await?.status(operation).await,
            AssetKind::Address => self.addresses().await?.status(operation).await,
            AssetKind::Image => self.images().await?.status(operation).await,
        }?)
    }

    async fn disks(&self) -> Result<Disks, AccountError> {
        Ok(match self.capacity {
            Capacity::Aws(spec) => Disks::Aws(disks::aws::Disks::new(&self.accounts.aws(&spec.region, self.capacity).await?, spec.zone.clone())),
            Capacity::Azure(spec) => Disks::Azure(disks::azure::Disks::new(self.accounts.azure(self.capacity)?, azure_location(spec), self.resource_group()?)),
            Capacity::Digitalocean(spec) => Disks::Digitalocean(disks::digitalocean::Disks::new(self.accounts.digitalocean(self.capacity)?, spec.region.clone())),
            Capacity::Google(spec) => Disks::Google(disks::google::Disks::new(self.accounts.google(self.capacity)?, google_zone(spec))),
            Capacity::Incus(spec) => {
                let pool = self.placement.as_ref().and_then(|placement| match placement {
                    DiskPlacement::StoragePool(pool) => Some(pool.clone()),
                    DiskPlacement::ResourceGroup(_) => None,
                });
                Disks::Incus(disks::incus::Disks::new(self.accounts.incus(spec)?, pool))
            }
            Capacity::Hostinger(_) | Capacity::Ssh(_) => return Err(self.unavailable()),
        })
    }

    async fn images(&self) -> Result<Images, AccountError> {
        Ok(match self.capacity {
            Capacity::Aws(spec) => Images::Aws(images::aws::Images::new(&self.accounts.aws(&spec.region, self.capacity).await?, spec.zone.clone())),
            Capacity::Azure(spec) => Images::Azure(images::azure::Images::new(self.accounts.azure(self.capacity)?, azure_location(spec), self.resource_group()?)),
            Capacity::Digitalocean(_) => Images::Digitalocean(images::digitalocean::Images::new(self.accounts.digitalocean(self.capacity)?)),
            Capacity::Google(spec) => Images::Google(images::google::Images::new(self.accounts.google(self.capacity)?, google_zone(spec))),
            Capacity::Incus(spec) => Images::Incus(images::incus::Images::new(self.accounts.incus(spec)?)),
            Capacity::Hostinger(_) | Capacity::Ssh(_) => return Err(self.unavailable()),
        })
    }

    async fn addresses(&self) -> Result<Addresses, AccountError> {
        Ok(match self.capacity {
            Capacity::Aws(spec) => Addresses::Aws(addresses::aws::Addresses::new(&self.accounts.aws(&spec.region, self.capacity).await?, spec.zone.clone())),
            Capacity::Azure(spec) => Addresses::Azure(addresses::azure::Addresses::new(self.accounts.azure(self.capacity)?, azure_location(spec), self.resource_group()?)),
            Capacity::Digitalocean(spec) => Addresses::Digitalocean(addresses::digitalocean::Addresses::new(self.accounts.digitalocean(self.capacity)?, spec.region.clone())),
            Capacity::Google(spec) => Addresses::Google(addresses::google::Addresses::new(self.accounts.google(self.capacity)?, google_zone(spec))),
            Capacity::Hostinger(_) | Capacity::Incus(_) | Capacity::Ssh(_) => return Err(self.unavailable()),
        })
    }

    fn resource_group(&self) -> Result<String, AccountError> {
        match &self.placement {
            Some(DiskPlacement::ResourceGroup(group)) => Ok(group.clone()),
            Some(DiskPlacement::StoragePool(_)) | None => Err(AccountError::Unavailable { target: self.capacity.to_string(), missing: "an Azure resource group" }),
        }
    }

    fn unavailable(&self) -> AccountError { AccountError::Unavailable { target: self.capacity.to_string(), missing: "independent storage, images or addresses" } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub async fn machines(&self, capacity: &Capacity) -> Result<Machines, AccountError> {
        let account = self.scope(capacity.credential_scope());
        Ok(match capacity {
            Capacity::Ssh(_) => return Err(AccountError::Unavailable { target: capacity.to_string(), missing: "a provider account" }),
            Capacity::Aws(spec) => Machines::Aws(Box::new(aws::Machines::new(account.aws(&spec.region, capacity).await?, spec.instance_type.clone(), spec.zone.clone()))),
            Capacity::Azure(spec) => Machines::Azure(azure::Machines::new(account.azure(capacity)?, account.clients.azure_skus.clone(), azure_location(spec), spec.size.clone())),
            Capacity::Digitalocean(spec) => Machines::Digitalocean(digitalocean::Machines::new(account.digitalocean(capacity)?, spec.region.clone(), spec.size.clone())),
            Capacity::Google(spec) => Machines::Google(google::Machines::new(account.google(capacity)?, google_zone(spec), spec.machine_type.clone())),
            Capacity::Hostinger(spec) => Machines::Hostinger(hostinger::Machines::new(account.hostinger(capacity)?, spec.plan.clone(), spec.data_center)),
            Capacity::Incus(spec) => Machines::Incus(incus::Machines::new(account.incus(spec)?, incus::Limits { cpus: spec.cpus, memory_bytes: spec.memory_bytes })),
        })
    }

    pub async fn offer(&self, capacity: &Capacity, at: Timestamp) -> Result<Option<Offer>, AccountError> {
        match capacity {
            Capacity::Ssh(_) => Ok(None),
            _ => Ok(Some(offers::read(&self.machines(capacity).await?, at).await?)),
        }
    }

    pub(crate) fn assets<'definition>(&self, capacity: &'definition Capacity, placement: Option<DiskPlacement>, credential: Option<&VariableName>) -> Assets<'definition> {
        Assets { accounts: self.scope(credential.or_else(|| capacity.credential_scope())), capacity, placement }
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

pub(crate) const fn retention(storage: StorageDisposition) -> DiskRetention {
    match storage {
        StorageDisposition::Retain => DiskRetention::Retain,
        StorageDisposition::Delete => DiskRetention::Delete,
    }
}

pub(crate) fn launch(server: &Server) -> Option<Launch> {
    match server {
        Server::Existing { .. } => None,
        Server::Droplet { image, vpc, subnet, ipv6 } => Some(Launch::Digitalocean(digitalocean::Launch { image: image.clone(), vpc: vpc.clone(), subnet: subnet.clone(), ipv6: *ipv6 })),
        Server::Ec2(spec) => Some(Launch::Aws(aws::Launch {
            image: spec.ami.clone(),
            subnet: spec.subnet.clone(),
            security_groups: spec.security_groups.clone(),
            ssh_key: spec.ssh_key.clone(),
            public_ip: spec.public_ip,
            user: spec.user.to_string(),
        })),
        Server::VirtualMachine(spec) => Some(Launch::Azure(azure::Launch {
            resource_group: spec.resource_group.clone(),
            image: match &spec.image {
                Image::Id(id) => azure::Image::Id(id.clone()),
                Image::Marketplace { publisher, offer, sku, version } => azure::Image::Marketplace { publisher: publisher.clone(), offer: offer.clone(), sku: sku.clone(), version: version.clone() },
            },
            network_interface: spec.network_interface.clone(),
            private: spec.private,
            user: spec.user.to_string(),
        })),
        Server::Compute(spec) => Some(Launch::Google(google::Launch {
            image: spec.image.clone(),
            network: spec.network.clone(),
            subnetwork: spec.subnetwork.clone(),
            external_ip: spec.external_ip,
            user: spec.user.to_string(),
        })),
        Server::Vps(spec) =>
            Some(Launch::Hostinger(hostinger::Launch { price: spec.price.clone(), template: spec.template, payment_method: spec.payment_method, post_install_script: spec.post_install_script })),
        Server::Incus(spec) => Some(Launch::Incus(incus::Launch {
            image: spec.image.clone(),
            remote: spec.remote.as_ref().map(|address| address.as_ref().clone()),
            pool: spec.pool.clone(),
            network: spec.network.clone(),
            profiles: spec.profiles.clone(),
            user: spec.user.to_string(),
        })),
    }
}

fn described<T>(found: Found<T>, describe: impl FnOnce(T) -> AssetDetails) -> Found<AssetDetails> {
    let Found { identity, owner, ready, observed } = found;
    Found { identity, owner, ready, observed: describe(observed) }
}

fn azure_location(spec: &zirbana::provider::azure::VirtualMachine) -> azure::Location {
    azure::Location { subscription: spec.subscription.clone(), region: spec.region.clone(), zone: spec.zone.clone() }
}

fn google_zone(spec: &zirbana::provider::google::Compute) -> google::Zone { google::Zone { project: spec.project.clone(), name: spec.zone.clone() } }
