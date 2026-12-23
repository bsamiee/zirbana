use core::num::NonZero;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::machine::{Capacity, DiskPlacement, DiskSlot, Server, StorageDisposition};
use zirbana::names::VariableName;
use zirbana::provider::azure::Image;
use zirbana_accounts::{Operation, Progress, Provider};
use zirbana_compute::addresses::{Address, AddressFamily, Addresses};
use zirbana_compute::disks::{Attachment, Disk, Disks};
use zirbana_compute::images::Images;
use zirbana_compute::machines::{DiskRetention, MachineIdentity, Machines, aws, azure, digitalocean, google, hostinger, incus};
use zirbana_compute::offers::Offer;
use zirbana_compute::{Identity, Lookup, Observation, Submission, is_same};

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

    pub(crate) async fn read(&self, kind: AssetKind, lookup: Lookup<'_>, disk: Option<&Identity>, machine: Option<MachineIdentity<'_>>) -> Result<Option<Observation<AssetDetails>>, AccountError> {
        Ok(match kind {
            AssetKind::Disk => self.disks().await?.read(lookup).await?.map(|found| found.map(AssetDetails::Disk)),
            AssetKind::Snapshot => self.disks().await?.read_snapshot(disk, lookup).await?.map(|found| found.map(|()| AssetDetails::Snapshot)),
            AssetKind::Address => self.addresses().await?.read(lookup).await?.map(|found| found.map(AssetDetails::Address)),
            AssetKind::Image => self.images().await?.read(lookup, machine).await?.map(|found| found.map(|()| AssetDetails::Image)),
        })
    }

    pub(crate) async fn change(&self, change: AssetChange<'_>, request: Uuid) -> Result<Submission, AccountError> {
        Ok(match change {
            AssetChange::CreateDisk { bytes, snapshot } => self.disks().await?.create(bytes, snapshot, request).await,
            AssetChange::AdoptDisk { disk } => self.disks().await?.adopt(disk, request).await,
            AssetChange::GrowDisk { disk, bytes, owner } => self.disks().await?.grow(disk, bytes, owner, request).await,
            AssetChange::AttachDisk { disk, machine, slot, owner } => {
                let interface = slot.map(|slot| match slot {
                    DiskSlot::Device(name) => name.clone(),
                    DiskSlot::Lun(index) => index.to_string(),
                });
                self.disks().await?.attach(disk, machine, interface.as_deref(), owner, request).await
            }
            AssetChange::DetachDisk { disk, machine, interface, owner } => self.disks().await?.detach(disk, machine, interface, owner, request).await,
            AssetChange::CreateSnapshot { disk, owner } => self.disks().await?.create_snapshot(disk, owner, request).await,
            AssetChange::CreateAddress { family, machine } => self.addresses().await?.create(family, machine, request).await,
            AssetChange::AssignAddress { address, machine, interface } => self.addresses().await?.assign(address, machine, interface, request).await,
            AssetChange::UnassignAddress { address, machine, interface } => self.addresses().await?.unassign(address, machine, interface, request).await,
            AssetChange::CreateImage { machine } => self.images().await?.create(machine, request).await,
        }?)
    }

    pub(crate) async fn delete(&self, found: Observation<AssetDetails>, source: Option<&Identity>, request: Uuid) -> Result<Submission, AccountError> {
        let Observation { identity, owner, ready, revision, observed } = found;
        Ok(match observed {
            AssetDetails::Disk(disk) => self.disks().await?.delete(&Observation { identity, owner, ready, revision, observed: disk }, request).await,
            AssetDetails::Snapshot => self.disks().await?.delete_snapshot(source, &Observation { identity, owner, ready, revision, observed: () }, request).await,
            AssetDetails::Address(address) => self.addresses().await?.delete(&Observation { identity, owner, ready, revision, observed: address }, request).await,
            AssetDetails::Image => self.images().await?.delete(&Observation { identity, owner, ready, revision, observed: () }, request).await,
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
            Capacity::Aws(spec) => aws::Region::new(self.accounts.aws(&spec.region, self.capacity).await?, spec.zone.clone()).into(),
            Capacity::Azure(spec) => self.resource_group(spec)?.into(),
            Capacity::Digitalocean(spec) => digitalocean::Region { client: self.accounts.digitalocean(self.capacity)?, slug: spec.region.clone() }.into(),
            Capacity::Google(spec) => google_zone(self.accounts.google(self.capacity)?, spec).into(),
            Capacity::Incus(spec) => {
                let pool = self.placement.as_ref().and_then(|placement| match placement {
                    DiskPlacement::StoragePool(pool) => Some(pool.clone()),
                    DiskPlacement::ResourceGroup(_) => None,
                });
                incus::Project { client: self.accounts.incus(spec)?, pool }.into()
            }
            Capacity::Hostinger(_) | Capacity::Ssh(_) => return Err(self.unavailable()),
        })
    }

    async fn images(&self) -> Result<Images, AccountError> {
        Ok(match self.capacity {
            Capacity::Aws(spec) => aws::Region::new(self.accounts.aws(&spec.region, self.capacity).await?, spec.zone.clone()).into(),
            Capacity::Azure(spec) => self.resource_group(spec)?.into(),
            Capacity::Digitalocean(spec) => digitalocean::Region { client: self.accounts.digitalocean(self.capacity)?, slug: spec.region.clone() }.into(),
            Capacity::Google(spec) => google_zone(self.accounts.google(self.capacity)?, spec).into(),
            Capacity::Incus(spec) => incus::Project { client: self.accounts.incus(spec)?, pool: None }.into(),
            Capacity::Hostinger(_) | Capacity::Ssh(_) => return Err(self.unavailable()),
        })
    }

    async fn addresses(&self) -> Result<Addresses, AccountError> {
        Ok(match self.capacity {
            Capacity::Aws(spec) => aws::Region::new(self.accounts.aws(&spec.region, self.capacity).await?, spec.zone.clone()).into(),
            Capacity::Azure(spec) => self.resource_group(spec)?.into(),
            Capacity::Digitalocean(spec) => digitalocean::Region { client: self.accounts.digitalocean(self.capacity)?, slug: spec.region.clone() }.into(),
            Capacity::Google(spec) => google_zone(self.accounts.google(self.capacity)?, spec).into(),
            Capacity::Hostinger(_) | Capacity::Incus(_) | Capacity::Ssh(_) => return Err(self.unavailable()),
        })
    }

    fn resource_group(&self, spec: &zirbana::provider::azure::VirtualMachine) -> Result<azure::ResourceGroup, AccountError> {
        match &self.placement {
            Some(DiskPlacement::ResourceGroup(name)) => Ok(azure::ResourceGroup { client: self.accounts.azure(self.capacity)?, location: azure_location(spec), name: Some(name.clone()) }),
            Some(DiskPlacement::StoragePool(_)) | None => Err(AccountError::Unavailable { target: self.capacity.to_string(), missing: "an Azure resource group" }),
        }
    }

    fn unavailable(&self) -> AccountError { AccountError::Unavailable { target: self.capacity.to_string(), missing: "independent storage, images or addresses" } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub async fn machines(&self, capacity: &Capacity, server: Option<&Server>) -> Result<Machines, AccountError> {
        let account = self.scope(capacity.credential_scope());
        Ok(match capacity {
            Capacity::Ssh(_) => return Err(AccountError::Unavailable { target: capacity.to_string(), missing: "a provider account" }),
            Capacity::Aws(spec) => {
                let launch = server.and_then(|server| match server {
                    Server::Ec2(settings) => Some(aws::Launch {
                        image: settings.ami.clone(),
                        subnet: settings.subnet.clone(),
                        security_groups: settings.security_groups.clone(),
                        ssh_key: settings.ssh_key.clone(),
                        public_ip: settings.public_ip,
                        user: settings.user.to_string(),
                    }),
                    _ => None,
                });
                aws::Machines { region: aws::Region::new(account.aws(&spec.region, capacity).await?, spec.zone.clone()), instance_type: spec.instance_type.clone(), launch }.into()
            }
            Capacity::Azure(spec) => {
                let settings = server.and_then(|server| match server {
                    Server::VirtualMachine(settings) => Some(settings),
                    _ => None,
                });
                let launch = settings.map(|settings| azure::Launch {
                    image: match &settings.image {
                        Image::Id(id) => azure::Image::Id(id.clone()),
                        Image::Marketplace { publisher, offer, sku, version } =>
                            azure::Image::Marketplace { publisher: publisher.clone(), offer: offer.clone(), sku: sku.clone(), version: version.clone() },
                    },
                    network_interface: settings.network_interface.clone(),
                    private: settings.private,
                    user: settings.user.to_string(),
                });
                let group = azure::ResourceGroup { client: account.azure(capacity)?, location: azure_location(spec), name: settings.map(|settings| settings.resource_group.clone()) };
                azure::Machines { group, size: spec.size.clone(), launch }.into()
            }
            Capacity::Digitalocean(spec) => {
                let launch = server.and_then(|server| match server {
                    Server::Droplet { image, vpc, subnet, ipv6 } => Some(digitalocean::Launch { image: image.clone(), vpc: vpc.clone(), subnet: subnet.clone(), ipv6: *ipv6 }),
                    _ => None,
                });
                digitalocean::Machines { region: digitalocean::Region { client: account.digitalocean(capacity)?, slug: spec.region.clone() }, size: spec.size.clone(), launch }.into()
            }
            Capacity::Google(spec) => {
                let launch = server.and_then(|server| match server {
                    Server::Compute(settings) => Some(google::Launch {
                        image: settings.image.clone(),
                        network: settings.network.clone(),
                        subnetwork: settings.subnetwork.clone(),
                        external_ip: settings.external_ip,
                        user: settings.user.to_string(),
                    }),
                    _ => None,
                });
                google::Machines { zone: google_zone(account.google(capacity)?, spec), machine_type: spec.machine_type.clone(), launch }.into()
            }
            Capacity::Hostinger(spec) => {
                let launch = server.and_then(|server| match server {
                    Server::Vps(settings) => Some(hostinger::Launch {
                        price: settings.price.clone(),
                        template: settings.template,
                        payment_method: settings.payment_method,
                        post_install_script: settings.post_install_script,
                    }),
                    _ => None,
                });
                hostinger::Machines::new(account.hostinger(capacity)?, spec.plan.clone(), spec.data_center, launch).into()
            }
            Capacity::Incus(spec) => {
                let settings = server.and_then(|server| match server {
                    Server::Incus(settings) => Some(settings),
                    _ => None,
                });
                let launch = settings.map(|settings| incus::Launch {
                    image: settings.image.clone(),
                    remote: settings.remote.as_ref().map(|address| address.as_ref().clone()),
                    network: settings.network.clone(),
                    profiles: settings.profiles.clone(),
                    user: settings.user.to_string(),
                });
                let project = incus::Project { client: account.incus(spec)?, pool: settings.and_then(|settings| settings.pool.clone()) };
                incus::Machines { project, limits: incus::Limits { cpus: spec.cpus, memory_bytes: spec.memory_bytes }, launch }.into()
            }
        })
    }

    pub async fn offer(&self, capacity: &Capacity, at: Timestamp) -> Result<Option<Offer>, AccountError> {
        match capacity {
            Capacity::Ssh(_) => Ok(None),
            _ => Ok(Some(self.machines(capacity, None).await?.offer(at).await?)),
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

fn azure_location(spec: &zirbana::provider::azure::VirtualMachine) -> azure::Location {
    azure::Location { subscription: spec.subscription.clone(), region: spec.region.clone(), zone: spec.zone.clone() }
}

fn google_zone(client: zirbana_accounts::google::Client, spec: &zirbana::provider::google::Compute) -> google::Zone { google::Zone { client, project: spec.project.clone(), name: spec.zone.clone() } }
