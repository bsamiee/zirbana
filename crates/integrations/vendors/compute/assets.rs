use core::net::IpAddr;
use core::num::NonZero;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_document::machine::{Capacity, ProviderLocation, ProviderScope};
use zirbana_document::machine::assets::{AddressFamily, DiskPlacement, DiskSlot};
use zirbana_document::measure::Size;
use zirbana_document::names::VariableName;

use super::AllocationError;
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

#[derive(Debug, Clone, Copy)]
pub enum Lookup<'resource> {
    Native(&'resource str),
    Attempt(Uuid),
}

impl<'resource> Lookup<'resource> {
    async fn observe<T>(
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Details {
    Disk { bytes: u64, attached: Vec<Attachment> },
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
    fn identified(id: impl Into<String>) -> Self { Self { id: Some(id.into()), native: None } }
}

#[derive(Debug)]
pub struct Assets<'definition, 'secrets> {
    capacity: &'definition Capacity,
    placement: Option<DiskPlacement>,
    accounts: Accounts<'secrets>,
}

impl<'definition, 'secrets> Assets<'definition, 'secrets> {
    #[must_use]
    pub fn new(capacity: &'definition Capacity, placement: Option<DiskPlacement>, credential: Option<&VariableName>, accounts: &Accounts<'secrets>) -> Self {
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
            Capacity::Aws(spec) => aws::find(&aws_sdk_ec2::Client::new(&self.accounts.aws(&spec.region, self.capacity).await?), spec, object, lookup).await,
            Capacity::Azure(spec) => arm::find(self.accounts.azure(self.capacity).await?, spec, self.resource_group()?, object, lookup).await,
            Capacity::Digitalocean(spec) => ocean::find(self.digitalocean_token()?, spec, object, lookup).await,
            Capacity::Google(spec) => gcp::find(self.accounts.google(self.capacity).await?, spec, object, lookup).await,
            Capacity::Incus(spec) => local::find(&self.accounts.incus(spec)?, &spec.project, self.storage_pool(), object, lookup).await,
            Capacity::Hostinger(_) | Capacity::Ssh(_) => Err(self.unsupported("independent provider storage resources")),
        }
    }

    pub async fn change(&self, change: Change<'_>, attempt: Uuid) -> Result<Receipt, AllocationError> {
        let rejected = AllocationError::Rejected;
        match self.capacity {
            Capacity::Aws(spec) => {
                let config = self.accounts.aws(&spec.region, self.capacity).await.map_err(rejected)?;
                aws::change(&aws_sdk_ec2::Client::new(&config), spec, change, attempt).await
            }
            Capacity::Azure(spec) => arm::change(self.accounts.azure(self.capacity).await.map_err(rejected)?, spec, self.resource_group().map_err(rejected)?, change, attempt).await,
            Capacity::Digitalocean(spec) => ocean::change(self.digitalocean_token().map_err(rejected)?, spec, change, attempt).await,
            Capacity::Google(spec) => gcp::change(self.accounts.google(self.capacity).await.map_err(rejected)?, spec, change, attempt).await,
            Capacity::Incus(spec) => local::change(&self.accounts.incus(spec).map_err(rejected)?, self.storage_pool(), change, attempt).await,
            Capacity::Hostinger(_) | Capacity::Ssh(_) => Err(rejected(self.unsupported("independent provider storage resources"))),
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

    fn digitalocean_token(&self) -> Result<&'secrets str, VendorsError> { self.accounts.token(zirbana_document::provider::digitalocean::CREDENTIAL, self.capacity) }

    fn unsupported(&self, reason: &str) -> VendorsError { super::mismatch(self.capacity, reason) }
}

fn gibibytes(provider: Provider, size: Size) -> Result<NonZero<u32>, AllocationError> {
    let size = size.0.get().div_ceil(bytesize::ByteSize::gib(1).as_u64());
    u32::try_from(size).ok().and_then(NonZero::new).ok_or_else(|| AllocationError::Rejected(sdk(provider, "represent the requested disk size in GiB")(size.to_string())))
}

fn resource(id: &str, immutable: &str, ready: bool, details: Details) -> Resource {
    Resource { identity: Identity { id: id.to_owned(), immutable: immutable.to_owned() }, owner: None, ready, details }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod arm;
mod aws;
mod gcp;
mod local;
mod ocean;
