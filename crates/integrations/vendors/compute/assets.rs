use core::net::IpAddr;
use core::num::NonZero;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_document::machine::assets::{AddressFamily, DiskPlacement, DiskSlot};
use zirbana_document::machine::{Capacity, ProviderLocation, ProviderScope};
use zirbana_document::measure::Size;
use zirbana_document::names::VariableName;

use super::digitalocean;
use super::lifecycle::{Completion, OwnedInstance};
use crate::account::{Accounts, Provider};
use crate::error::{VendorsError, sdk};

// --- [RESOURCES] -----------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Object<'resource> {
    Disk,
    Snapshot { disk: Option<&'resource Identity> },
    Address,
    Image { machine: Option<OwnedInstance<'resource>> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Disk,
    Snapshot,
    Address,
    Image,
}

impl Object<'_> {
    #[must_use]
    pub const fn kind(self) -> Kind {
        match self {
            Self::Disk => Kind::Disk,
            Self::Snapshot { .. } => Kind::Snapshot,
            Self::Address => Kind::Address,
            Self::Image { .. } => Kind::Image,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Lookup<'resource> {
    Native(&'resource str),
    Attempt(Uuid),
}

impl<'resource> Lookup<'resource> {
    pub(super) async fn observe<T>(
        self,
        existing: impl AsyncFnOnce(&'resource str) -> Result<Option<T>, VendorsError>,
        recover: impl AsyncFnOnce(Uuid) -> Result<Option<T>, VendorsError>,
        describe: impl FnOnce(T) -> Result<Resource, VendorsError>,
    ) -> Result<Option<Resource>, VendorsError> {
        match self {
            Self::Native(id) => existing(id).await,
            Self::Attempt(id) => recover(id).await,
        }?
        .map(describe)
        .transpose()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    pub id: String,
    pub immutable: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    pub machine: String,
    pub interface: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Resource {
    pub identity: Identity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<Uuid>,
    pub ready: bool,
    pub details: Details,
}

impl Resource {
    pub(super) const fn owned(mut self, owner: Option<Uuid>) -> Self {
        self.owner = owner;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Details {
    Disk { bytes: Option<u64>, attached: Vec<Attachment> },
    Snapshot,
    Address { ip: Option<IpAddr>, assigned: Vec<Attachment> },
    Image,
}

impl Details {
    #[must_use]
    pub fn attachments(&self) -> Option<&[Attachment]> {
        match self {
            Self::Disk { attached, .. } => Some(attached),
            Self::Address { assigned, .. } => Some(assigned),
            Self::Image | Self::Snapshot => None,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Change<'resource> {
    CreateDisk { size: Size, snapshot: Option<&'resource Identity> },
    AdoptDisk { disk: &'resource Identity },
    GrowDisk { disk: &'resource Identity, size: Size, owner: Option<Uuid> },
    AttachDisk { disk: &'resource Identity, machine: OwnedInstance<'resource>, slot: Option<&'resource DiskSlot>, owner: Option<Uuid> },
    DetachDisk { disk: &'resource Identity, machine: OwnedInstance<'resource>, interface: Option<&'resource str>, owner: Option<Uuid> },
    CaptureSnapshot { disk: &'resource Identity, owner: Option<Uuid> },
    ReserveAddress { family: AddressFamily },
    AssignAddress { address: &'resource Identity, machine: OwnedInstance<'resource>, interface: Option<&'resource str>, configuration: Option<&'resource str> },
    UnassignAddress { address: &'resource Identity, machine: OwnedInstance<'resource>, interface: Option<&'resource str> },
    CaptureImage { machine: OwnedInstance<'resource> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    pub id: Option<String>,
    pub native: Option<super::lifecycle::Receipt>,
}

impl Receipt {
    pub(super) fn identified(id: impl Into<String>) -> Self { Self { id: Some(id.into()), native: None } }
}

#[derive(Debug)]
pub struct Assets<'definition> {
    capacity: &'definition Capacity,
    placement: Option<DiskPlacement>,
    accounts: Accounts,
}

impl<'definition> Assets<'definition> {
    #[must_use]
    pub fn new(capacity: &'definition Capacity, placement: Option<DiskPlacement>, credential: Option<&VariableName>, accounts: &Accounts) -> Self {
        Self { capacity, placement, accounts: accounts.scope(credential.or_else(|| capacity.credential_scope())) }
    }

    #[must_use]
    pub fn scope(&self) -> (Option<ProviderScope<'_>>, Option<&DiskPlacement>) {
        let selected = self.capacity.provider_scope().map(|scope| ProviderScope { credential: self.accounts.prefix(), ..scope });
        (selected, self.placement.as_ref())
    }

    #[must_use]
    pub fn accepts(&self, capacity: &Capacity) -> bool {
        use ProviderLocation::{Aws, Azure, Digitalocean, Google, Incus};

        let selected = self.capacity.provider_scope().map(|scope| scope.location);
        let destination = capacity.provider_scope().map(|scope| scope.location);
        match (selected, destination) {
            (Some(Aws { region, .. }), Some(Aws { region: target, .. })) => region == target,
            (Some(Azure { subscription, region, .. }), Some(Azure { subscription: target, region: location, .. })) =>
                subscription.eq_ignore_ascii_case(target) && region.eq_ignore_ascii_case(location),
            (Some(Digitalocean { region }), Some(Digitalocean { region: target })) => region.zip(target).is_none_or(|(region, target)| region == target),
            (Some(Google { project, zone }), Some(Google { project: target, zone: location })) => project == target && zone == location,
            (Some(Incus { endpoint, project }), Some(Incus { endpoint: target, project: location })) => endpoint == target && project == location,
            _ => false,
        }
    }

    #[must_use]
    pub fn same_id(&self, left: &str, right: &str) -> bool {
        match self.capacity {
            Capacity::Azure(_) => left.eq_ignore_ascii_case(right),
            _ => left == right,
        }
    }

    pub async fn find(&self, object: Object<'_>, lookup: Lookup<'_>) -> Result<Option<Resource>, VendorsError> {
        match self.capacity {
            Capacity::Aws(spec) => super::aws::assets::find(&aws_sdk_ec2::Client::new(&self.accounts.aws(&spec.region, self.capacity).await?), spec, object, lookup).await,
            Capacity::Azure(spec) => super::azure::assets::find(self.accounts.azure(self.capacity).await?, spec, self.resource_group()?, object, lookup).await,
            Capacity::Digitalocean(spec) => digitalocean::storage::find(&self.accounts.digitalocean(self.capacity)?, spec, object, lookup).await,
            Capacity::Google(spec) => super::google::assets::find(self.accounts.google(self.capacity).await?, spec, object, lookup).await,
            Capacity::Incus(spec) => super::incus::assets::find(&self.accounts.incus(spec)?, &spec.project, self.storage_pool(), object, lookup).await,
            Capacity::Hostinger(_) | Capacity::Ssh(_) => Err(self.unsupported("independent provider storage resources")),
        }
    }

    pub async fn change(&self, change: Change<'_>, attempt: Uuid) -> Result<Receipt, VendorsError> {
        match self.capacity {
            Capacity::Aws(spec) => {
                let config = self.accounts.aws(&spec.region, self.capacity).await?;
                super::aws::assets::change(&aws_sdk_ec2::Client::new(&config), spec, change, attempt).await
            }
            Capacity::Azure(spec) => super::azure::assets::change(self.accounts.azure(self.capacity).await?, spec, self.resource_group()?, change, attempt).await,
            Capacity::Digitalocean(spec) => digitalocean::storage::change(&self.accounts.digitalocean(self.capacity)?, spec, change, attempt).await,
            Capacity::Google(spec) => Box::pin(super::google::assets::change(self.accounts.google(self.capacity).await?, spec, change, attempt)).await,
            Capacity::Incus(spec) => super::incus::assets::change(&self.accounts.incus(spec)?, self.storage_pool(), change, attempt).await,
            Capacity::Hostinger(_) | Capacity::Ssh(_) => Err(self.unsupported("independent provider storage resources")),
        }
    }

    pub async fn retire(&self, expected: &Resource, source: Object<'_>, attempt: Uuid) -> Result<Receipt, VendorsError> {
        let identity = &expected.identity;
        let kind = source.kind();
        let owner = expected.owner.ok_or_else(|| self.unsupported("retiring an asset requires its recorded allocation"))?;
        let Some(current) = self.find(source, Lookup::Native(&identity.id)).await? else { return Ok(Receipt::identified(&identity.id)) };
        let changed = || self.unsupported("the asset has changed identity, ownership, or attachments");
        let () = (current.owner == Some(owner)
            && self.same_id(&current.identity.immutable, &identity.immutable)
            && self.same_id(&current.identity.id, &identity.id)
            && current.details.attachments().is_none_or(<[Attachment]>::is_empty))
        .then_some(())
        .ok_or_else(changed)?;
        match self.capacity {
            Capacity::Aws(spec) => {
                let config = self.accounts.aws(&spec.region, self.capacity).await?;
                super::aws::assets::retire(&aws_sdk_ec2::Client::new(&config), kind, &current.identity).await
            }
            Capacity::Azure(spec) => super::azure::assets::retire(self.accounts.azure(self.capacity).await?, spec, kind, &current.identity, owner, attempt).await,
            Capacity::Digitalocean(spec) => digitalocean::storage::retire(&self.accounts.digitalocean(self.capacity)?, spec, kind, &current.identity, owner).await,
            Capacity::Google(spec) => super::google::assets::retire(self.accounts.google(self.capacity).await?, spec, kind, &current.identity, attempt).await,
            Capacity::Incus(spec) => super::incus::assets::retire(&self.accounts.incus(spec)?, self.storage_pool(), kind, &current.identity, owner).await,
            Capacity::Hostinger(_) | Capacity::Ssh(_) => Err(self.unsupported("independent provider storage resources")),
        }
    }

    pub async fn ready(&self, receipt: &Receipt) -> Result<Completion, VendorsError> {
        match &receipt.native {
            Some(receipt) => self.accounts.scoped_change_status(self.capacity, receipt).await,
            None => Ok(Completion::Finished),
        }
    }

    fn resource_group(&self) -> Result<&str, VendorsError> {
        match &self.placement {
            Some(DiskPlacement::ResourceGroup(group)) => Ok(group),
            Some(DiskPlacement::StoragePool(_)) | None => Err(self.unsupported("the resource needs an Azure resource group")),
        }
    }

    fn storage_pool(&self) -> Option<&str> {
        match &self.placement {
            Some(DiskPlacement::StoragePool(pool)) => Some(pool),
            Some(DiskPlacement::ResourceGroup(_)) | None => None,
        }
    }

    fn unsupported(&self, reason: &str) -> VendorsError { super::mismatch(self.capacity, reason) }
}

pub(super) fn gibibytes(provider: Provider, size: Size) -> Result<NonZero<u32>, VendorsError> {
    let size = size.0.get().div_ceil(bytesize::ByteSize::gib(1).as_u64());
    u32::try_from(size).ok().and_then(NonZero::new).ok_or_else(|| sdk(provider, "represent the requested disk size in GiB")(size.to_string()))
}

pub(super) fn resource(id: &str, immutable: &str, ready: bool, details: Details) -> Resource {
    Resource { identity: Identity { id: id.to_owned(), immutable: immutable.to_owned() }, owner: None, ready, details }
}
