use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana::machine::{Capacity, DiskPlacement, ServerConnection, StorageDisposition};
use zirbana::provider::azure::Image;
use zirbana_accounts::Provider;
use zirbana_compute::addresses::{Address, Addresses};
use zirbana_compute::disks::{Attachment, Disk};
use zirbana_compute::machines::{DiskDisposition, DiskRetention, Machines, aws, azure, digitalocean, google, hostinger, incus};
use zirbana_compute::offers::Offer;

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
    pub(crate) fn attachments(&self) -> &[Attachment] {
        match self {
            Self::Disk(disk) => &disk.attached,
            Self::Address(address) => &address.assigned,
            Self::Snapshot | Self::Image => &[],
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Accounts {
    pub(crate) async fn machines(&self, capacity: &Capacity, login: Option<ServerConnection>) -> Result<Machines, AccountError> {
        let account = self.scope(capacity.credential_scope());
        Ok(match capacity {
            Capacity::Ssh(_) => return Err(AccountError::Unavailable { target: capacity.to_string(), missing: "a provider account" }),
            Capacity::Aws(spec) => {
                let launch = spec.ami.clone().zip(login).map(|(image, login)| aws::Launch {
                    image,
                    subnet: spec.subnet.clone(),
                    security_groups: spec.security_groups.clone(),
                    ssh_key: spec.ssh_key.clone(),
                    public_ip: spec.public_ip,
                    user: login.user.to_string(),
                });
                aws::Machines { region: account.aws_region(capacity, spec).await?, instance_type: spec.instance_type.clone(), launch }.into()
            }
            Capacity::Azure(spec) => {
                let launch = spec.image.as_ref().zip(login).map(|(image, login)| azure::Launch {
                    image: match image {
                        Image::Id(id) => azure::Image::Id(id.clone()),
                        Image::Marketplace { publisher, offer, sku, version } =>
                            azure::Image::Marketplace { publisher: publisher.clone(), offer: offer.clone(), sku: sku.clone(), version: version.clone() },
                    },
                    network_interface: spec.network_interface.clone(),
                    private: login.private,
                    user: login.user.to_string(),
                });
                azure::Machines { group: account.azure_group(capacity, spec, spec.resource_group.clone())?, size: spec.size.clone(), launch }.into()
            }
            Capacity::Digitalocean(spec) => {
                let launch = spec.image.clone().map(|image| digitalocean::Launch { image, vpc: spec.vpc.clone(), subnet: spec.subnet.clone(), ipv6: spec.ipv6 });
                digitalocean::Machines { region: digitalocean::Region { client: account.digitalocean(capacity)?, slug: spec.region.clone() }, size: spec.size.clone(), launch }.into()
            }
            Capacity::Google(spec) => {
                let launch = spec.image.clone().zip(login).map(|(image, login)| google::Launch {
                    image,
                    network: spec.network.clone(),
                    subnetwork: spec.subnetwork.clone(),
                    external_ip: spec.external_ip,
                    user: login.user.to_string(),
                });
                google::Machines { zone: account.google_zone(capacity, spec)?, machine_type: spec.machine_type.clone(), launch }.into()
            }
            Capacity::Hostinger(spec) => {
                let launch = spec.order.as_ref().map(|order| hostinger::Launch {
                    price: order.price.clone(),
                    template: order.template,
                    payment_method: order.payment_method,
                    post_install_script: order.post_install_script,
                });
                hostinger::Machines::new(account.hostinger(capacity)?, spec.plan.clone(), spec.data_center, launch).into()
            }
            Capacity::Incus(spec) => {
                let launch = spec.image.clone().zip(login).map(|(image, login)| incus::Launch {
                    image,
                    remote: spec.remote.as_ref().map(|address| address.as_ref().clone()),
                    network: spec.network.clone(),
                    profiles: (!spec.profiles.is_empty()).then(|| spec.profiles.clone()),
                    user: login.user.to_string(),
                });
                let project = incus::Project { client: account.incus(spec)?, pool: spec.pool.clone() };
                incus::Machines { project, limits: incus::Limits { cpus: spec.cpus, memory_bytes: spec.memory_bytes }, launch }.into()
            }
        })
    }

    pub(crate) async fn offer(&self, capacity: &Capacity, at: Timestamp) -> Result<Option<Offer>, AccountError> {
        match capacity {
            Capacity::Ssh(_) => Ok(None),
            _ => Ok(Some(self.machines(capacity, None).await?.offer(at).await?)),
        }
    }

    pub(crate) async fn storage<T>(&self, capacity: &Capacity, placement: Option<&DiskPlacement>) -> Result<T, AccountError>
    where T: From<aws::Region> + From<azure::ResourceGroup> + From<digitalocean::Region> + From<google::Zone> + From<incus::Project> {
        match (capacity, placement) {
            (Capacity::Incus(spec), placement) => {
                let pool = placement.and_then(|placement| if let DiskPlacement::StoragePool(pool) = placement { Some(pool.clone()) } else { None });
                Ok(incus::Project { client: self.incus(spec)?, pool }.into())
            }
            _ => self.placed(capacity, placement).await,
        }
    }

    pub(crate) async fn addresses(&self, capacity: &Capacity, placement: Option<&DiskPlacement>) -> Result<Addresses, AccountError> { self.placed(capacity, placement).await }

    async fn placed<T>(&self, capacity: &Capacity, placement: Option<&DiskPlacement>) -> Result<T, AccountError>
    where T: From<aws::Region> + From<azure::ResourceGroup> + From<digitalocean::Region> + From<google::Zone> {
        let unavailable = |missing| AccountError::Unavailable { target: capacity.to_string(), missing };
        match (capacity, placement) {
            (Capacity::Aws(spec), _) => Ok(self.aws_region(capacity, spec).await?.into()),
            (Capacity::Azure(spec), Some(DiskPlacement::ResourceGroup(group))) => Ok(self.azure_group(capacity, spec, Some(group.clone()))?.into()),
            (Capacity::Azure(_), _) => Err(unavailable("an Azure resource group")),
            (Capacity::Digitalocean(spec), _) => Ok(digitalocean::Region { client: self.digitalocean(capacity)?, slug: spec.region.clone() }.into()),
            (Capacity::Google(spec), _) => Ok(self.google_zone(capacity, spec)?.into()),
            (Capacity::Hostinger(_) | Capacity::Incus(_) | Capacity::Ssh(_), _) => Err(unavailable("independent storage, images or addresses")),
        }
    }

    async fn aws_region(&self, capacity: &Capacity, spec: &zirbana::provider::aws::Ec2) -> Result<aws::Region, AccountError> {
        Ok(aws::Region::new(self.aws(&spec.region, capacity).await?, spec.zone.clone()))
    }

    fn azure_group(&self, capacity: &Capacity, spec: &zirbana::provider::azure::VirtualMachine, name: Option<String>) -> Result<azure::ResourceGroup, AccountError> {
        let location = azure::Location { subscription: spec.subscription.clone(), region: spec.region.clone(), zone: spec.zone.clone() };
        Ok(azure::ResourceGroup { client: self.azure(capacity)?, location, name })
    }

    fn google_zone(&self, capacity: &Capacity, spec: &zirbana::provider::google::Compute) -> Result<google::Zone, AccountError> {
        Ok(google::Zone { client: self.google(capacity)?, project: spec.project.clone(), name: spec.zone.clone() })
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
