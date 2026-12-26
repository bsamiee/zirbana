use core::{iter, num::NonZero};
use std::collections::BTreeMap;

use itertools::Itertools;

use crate::environment::Scope;
use crate::errors::{Refusal, repeated};
use crate::machine::{AssetOption, Offering, ProviderLocation, ProviderScope};
use crate::reference::{Address, Id, Kind, Origin, ResourceOptions};
use crate::schema::{builder, record, words};
use crate::{names::VariableName, project::cycles, provider::ProviderName, quantities::Size};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(untagged)]
pub enum Asset<'environment> {
    Disk(&'environment Disk),
    Snapshot(&'environment DiskSnapshot),
    Address(&'environment ReservedAddress),
    Image(&'environment Image),
}

struct AssetReferences<'environment> {
    origin: &'environment Origin,
    credential: Option<&'environment VariableName> = None,
    on: Option<(&'static str, &'environment Id<{ Kind::Machine }>)> = None,
    source: Option<(&'static str, Address)> = None,
    attached: bool = false,
}

impl<'environment> Asset<'environment> {
    fn references(self) -> AssetReferences<'environment> {
        match self {
            Self::Disk(Disk { on, snapshot, detached, credential, origin, .. }) => {
                let source = snapshot.as_ref().map(|snapshot| ("snapshot", Address::from(snapshot)));
                AssetReferences { origin, credential: credential.as_ref(), on: Some(("on", on)), source, attached: !detached }
            }
            Self::Snapshot(DiskSnapshot { source, credential, origin, .. }) => {
                let (on, source) = match source {
                    SnapshotSource::Disk(disk) => (None, Some(("source", Address::from(disk)))),
                    SnapshotSource::Machine(machine) => (Some(("source", machine)), None),
                };
                AssetReferences { origin, credential: credential.as_ref(), on, source, .. }
            }
            Self::Address(ReservedAddress { on, detached, credential, origin, .. }) => AssetReferences { origin, credential: credential.as_ref(), on: Some(("on", on)), attached: !detached, .. },
            Self::Image(Image { machine, origin, .. }) => AssetReferences { origin, on: Some(("machine", machine)), .. },
        }
    }

    #[must_use]
    pub fn address(self) -> Address {
        match self {
            Self::Disk(spec) => Address::from(&spec.id),
            Self::Snapshot(spec) => Address::from(&spec.id),
            Self::Address(spec) => Address::from(&spec.id),
            Self::Image(spec) => Address::from(&spec.id),
        }
    }

    #[must_use]
    pub fn origin(self) -> &'environment Origin { self.references().origin }

    #[must_use]
    pub fn credential_scope(self) -> Option<&'environment VariableName> { self.references().credential }

    #[must_use]
    pub fn machine(self) -> Option<&'environment Id<{ Kind::Machine }>> { self.references().on.map(|(_, machine)| machine) }

    #[must_use]
    pub fn attachment(self) -> Option<&'environment Id<{ Kind::Machine }>> {
        let AssetReferences { on, attached, .. } = self.references();
        on.filter(|_| attached).map(|(_, machine)| machine)
    }

    #[must_use]
    pub fn dependency(self) -> Option<Address> { self.references().source.map(|(_, source)| source) }

    #[must_use]
    pub fn compatible_with(self, source: ProviderScope<'_>, target: ProviderScope<'_>) -> bool {
        let is_in_place = match (self, source.location, target.location.zone()) {
            (Self::Disk(_), ProviderLocation::Aws { region, zone: Some(zone) }, Some(other)) => zone == other || zone.starts_with(region) != other.starts_with(region),
            (Self::Disk(_), ProviderLocation::Aws { .. }, _) | (Self::Snapshot(_) | Self::Address(_) | Self::Image(_), ..) => true,
            (Self::Disk(_), location, other) => location.zone() == other,
        };
        source.shares_region(target) && is_in_place
    }

    fn provider_options(self) -> Vec<(&'static str, AssetOption)> {
        match self {
            Self::Disk(Disk { slot, placement, kind, .. }) => {
                let kind = kind.as_ref().map(|_| ("kind", AssetOption::DiskKind));
                let slot = slot.as_ref().map(|slot| match slot {
                    DiskSlot::Device(_) => ("slot", AssetOption::Device),
                    DiskSlot::Lun(_) => ("slot", AssetOption::Lun),
                });
                let placement = placement.as_ref().map(|placement| match placement {
                    DiskPlacement::ResourceGroup(_) => ("placement", AssetOption::ResourceGroup),
                    DiskPlacement::StoragePool(_) => ("placement", AssetOption::StoragePool),
                });
                iter::chain(slot, placement).chain(kind).collect()
            }
            Self::Address(ReservedAddress { resource_group, interface, family, origin, .. }) => {
                let group = resource_group.as_ref().map(|_| ("resourceGroup", AssetOption::ResourceGroup));
                let interface = interface.as_ref().map(|_| ("interface", AssetOption::Interface));
                let family = (*family == AddressFamily::Ipv6 && *origin == Origin::Create).then_some(("family", AssetOption::Ipv6));
                iter::chain(group, interface).chain(family).collect()
            }
            Self::Snapshot(_) | Self::Image(_) => Vec::new(),
        }
    }

    fn origin_conflict(self) -> Option<(&'static str, String)> {
        match self {
            Self::Disk(Disk { id, size: None, origin: Origin::Create, .. }) => Some(("size", format!("`{id}` is a new disk. State its size, such as `50 GB`"))),
            Self::Disk(Disk { id, snapshot: Some(_), origin: Origin::Existing(_) | Origin::Adopt(_), .. }) =>
                Some(("snapshot", format!("`{id}` is a disk that exists and holds its own data. Drop `snapshot`"))),
            Self::Snapshot(DiskSnapshot { id, source: SnapshotSource::Machine(_), origin: Origin::Create, .. }) =>
                Some(("source", format!("`{id}` is a new snapshot, which captures a disk. State a declared disk"))),
            _ => None,
        }
    }
}

// --- [DISKS]

#[record]
#[schemars(description = "Block storage that outlives its machine.", transform = builder(&["id"]))]
pub struct Disk {
    pub id: Id<{ Kind::Disk }>,
    #[schemars(description = "Machine to attach the disk to. It also selects the provider account and location.")]
    pub on: Id<{ Kind::Machine }>,
    #[schemars(description = "Capacity. Required for a new disk. A larger size grows the disk.")]
    pub size: Option<Size> = None,
    #[schemars(description = "Type of a new disk. Omit for `gp3` at AWS, `Standard_LRS` at Azure and `pd-standard` at Google Cloud.")]
    pub kind: Option<DiskKind> = None,
    #[schemars(description = "Snapshot whose contents a new disk starts with.")]
    pub snapshot: Option<Id<{ Kind::Snapshot }>> = None,
    #[schemars(description = "Filesystem to mount at boot and grow on the attached Linux machine. A blank new disk gets this filesystem. \
        An existing filesystem keeps its data and must have this type.")]
    pub filesystem: Option<DiskFilesystem> = None,
    #[schemars(description = "Keep the disk in the machine's location without attaching it.")]
    pub detached: bool = false,
    pub slot: Option<DiskSlot> = None,
    pub placement: Option<DiskPlacement> = None,
    #[schemars(description = "Credential variable prefix for a detached disk. Omit to use the account selected by `on`, which an attached disk always does.")]
    pub credential: Option<VariableName> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

#[words]
pub enum DiskFilesystem {
    Ext4,
    Xfs,
}

#[record]
#[schemars(description = "Type and speed of a disk at AWS, Azure or Google Cloud.", transform = builder(&["name"]))]
pub struct DiskKind {
    #[schemars(description = "Name of the type at the provider, such as `io2`, `Premium_LRS` or `pd-ssd`.")]
    pub name: ProviderName,
    #[schemars(description = "Provisioned IOPS, for a type that takes them.")]
    pub iops: Option<NonZero<u32>> = None,
    #[schemars(description = "Provisioned throughput in MiB per second, or MB per second at Azure, for a type that takes it.")]
    pub throughput: Option<NonZero<u32>> = None,
}

#[record(PartialOrd, Ord)]
#[schemars(description = "Position at which the provider attaches the disk.")]
pub enum DiskSlot {
    Device(ProviderName),
    Lun(u32),
}

#[record]
#[schemars(description = "Azure resource group or Incus storage pool that holds the disk.")]
pub enum DiskPlacement {
    ResourceGroup(ProviderName),
    StoragePool(ProviderName),
}

#[record]
#[schemars(description = "Point-in-time copy of a disk.", transform = builder(&["id", "source"]))]
pub struct DiskSnapshot {
    pub id: Id<{ Kind::Snapshot }>,
    pub source: SnapshotSource,
    #[schemars(description = "Credential variable prefix for a snapshot that a machine locates. Omit to use the account selected by `source`. A snapshot of a disk is in the account of the disk.")]
    pub credential: Option<VariableName> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

#[record(derive_more::From)]
#[serde(untagged, expecting = "expected a declared disk to capture, or the machine in whose account and location an existing snapshot is")]
#[schemars(description = "Disk to capture. For a snapshot that already exists, a machine in its account and location also locates it.")]
pub enum SnapshotSource {
    Disk(Id<{ Kind::Disk }>),
    Machine(Id<{ Kind::Machine }>),
}

// --- [ADDRESSES]

#[record]
#[schemars(description = "Public address that outlives its machine.", transform = builder(&["id"]))]
pub struct ReservedAddress {
    pub id: Id<{ Kind::Address }>,
    #[schemars(description = "Machine to assign the address to. It also selects the provider account and location.")]
    pub on: Id<{ Kind::Machine }>,
    #[schemars(description = "Address family of a new address. Defaults to IPv4.")]
    pub family: AddressFamily = AddressFamily::Ipv4,
    #[schemars(description = "Reserve the address in the machine's location without assigning it.")]
    pub detached: bool = false,
    #[schemars(description = "Provider network interface ID. Specify it when the machine has no unique primary interface.")]
    pub interface: Option<ProviderName> = None,
    #[schemars(description = "Azure resource group for the public address. Omit elsewhere.")]
    pub resource_group: Option<ProviderName> = None,
    #[schemars(description = "Credential variable prefix for a detached address. Omit to use the account selected by `on`, which an attached address always does.")]
    pub credential: Option<VariableName> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

#[words(Default)]
pub enum AddressFamily {
    #[default]
    Ipv4,
    Ipv6,
}

// --- [IMAGES]

#[record]
#[schemars(rename = "MachineImage", description = "Machine image captured from a boot disk.", transform = builder(&["id", "machine"]))]
pub struct Image {
    pub id: Id<{ Kind::Image }>,
    #[schemars(description = "Stopped machine whose boot disk becomes the image. For an image that already exists, any machine in its account and location.")]
    pub machine: Id<{ Kind::Machine }>,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn check(scope: &Scope<'_>) -> Vec<Refusal> {
    let assets = &scope.environment.assets().map(|asset| (asset.address(), asset)).collect::<BTreeMap<_, _>>();
    let sources = assets.iter().filter_map(|(address, asset)| Some((address, assets.get_key_value(&asset.dependency()?)?.0)));
    let looped = &cycles(sources);
    let refused = scope.environment.asset_sites().flat_map(|(at, asset)| {
        let (address, offering) = (asset.address(), offering_for_asset(scope, assets, asset));
        let AssetReferences { credential, on, source, .. } = asset.references();
        let unheld = on.and_then(|(field, id)| {
            let reason = match scope.machine(id) {
                None => scope.absent(id)?,
                Some(_) if offering.is_some() => return None,
                Some(machine) => format!("`{id}` is {}, where the engine manages no {}", machine.capacity, address.kind()),
            };
            Some((field, reason))
        });
        let unmade = source.and_then(|(field, source)| {
            let reason = match assets.get(&source) {
                None => scope.absent(source)?,
                Some(_) if looped.contains_key(&address) => format!("`{address}` is made from itself, through `{source}`"),
                Some(&held) if held.compatible_with(offering_for_asset(scope, assets, held)?.scope, offering?.scope) => return None,
                Some(_) => format!("`{source}` is at another provider, account or location than `{address}`"),
            };
            Some((field, reason))
        });
        let strayed = offering.filter(|held| credential.is_some() && held.scope.credential != credential);
        let strayed = strayed.map(|_| ("credential", format!("`{address}` is in the account of the disk it captures. Drop `credential`")));
        let foreign = asset.attachment().zip(offering).filter(|(machine, held)| scope.machine(machine).is_some_and(|stated| stated.capacity.credential_scope() != held.scope.credential));
        let foreign = foreign.map(|(machine, _)| ("credential", format!("`{address}` attaches to `{machine}`, so it is in the account of that machine. Drop `credential`")));
        let options = asset.provider_options().into_iter().filter(|(_, option)| offering.is_some_and(|offering| !offering.options.contains(option)));
        let options = options.map(|(field, option)| (field, format!("`{address}` states {option}, which its provider does not take")));
        let faults = [unheld, unmade, strayed, foreign, asset.origin_conflict()].into_iter().flatten().chain(options);
        faults.map(|(field, reason)| at.key(field).refuse(reason)).collect_vec()
    });
    let slots = scope.site.rows("disks", &scope.environment.disks).filter(|(_, disk)| !disk.detached);
    let slots = slots.filter_map(|(at, disk)| Some(((&disk.on, disk.slot.as_ref()?), at.key("slot"))));
    refused.chain(repeated(slots, |(machine, _)| format!("another disk is attached to `{machine}` at this slot"))).collect()
}

fn offering_for_asset<'document>(scope: &Scope<'document>, assets: &BTreeMap<Address, Asset<'document>>, asset: Asset<'document>) -> Option<Offering<'document>> {
    let holder = if asset.machine().is_some() { asset } else { *assets.get(&asset.dependency()?)? };
    let offering = scope.machine(holder.machine()?)?.capacity.offering()?;
    let credential = holder.credential_scope().or(offering.scope.credential);
    offering.assets.contains(&holder.address().kind()).then_some(Offering { scope: ProviderScope { credential, ..offering.scope }, ..offering })
}
