use std::collections::BTreeMap;

use itertools::Itertools;

use crate::environment::Scope;
use crate::errors::Refusal;
use crate::machine::{AssetOption, ProviderLocation};
use crate::names::VariableName;
use crate::project::cycles;
use crate::quantities::Size;
use crate::reference::{Address, Id, Kind, Origin, ResourceOptions};
use crate::schema::{builder, record, words};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asset<'environment> {
    Disk(&'environment Disk),
    Snapshot(&'environment DiskSnapshot),
    Address(&'environment ReservedAddress),
    Image(&'environment Image),
}

impl<'environment> Asset<'environment> {
    fn options(self) -> impl Iterator<Item = (&'static str, AssetOption)> {
        let stated = match self {
            Self::Disk(Disk { slot, placement, .. }) => [
                slot.as_ref().map(|slot| ("slot", if matches!(slot, DiskSlot::Lun(_)) { AssetOption::Lun } else { AssetOption::Device })),
                placement.as_ref().map(|placement| ("placement", if matches!(placement, DiskPlacement::ResourceGroup(_)) { AssetOption::ResourceGroup } else { AssetOption::StoragePool })),
                None,
            ],
            Self::Address(ReservedAddress { resource_group, interface, family, origin, .. }) => [
                resource_group.as_ref().map(|_| ("resourceGroup", AssetOption::ResourceGroup)),
                interface.as_ref().map(|_| ("interface", AssetOption::Interface)),
                (*family == AddressFamily::Ipv6 && *origin == Origin::Create).then_some(("family", AssetOption::Ipv6)),
            ],
            Self::Snapshot(_) | Self::Image(_) => [None; 3],
        };
        stated.into_iter().flatten()
    }

    const fn unstated(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Disk(Disk { size: None, origin: Origin::Create, .. }) => Some(("size", "a new disk needs a size")),
            Self::Disk(Disk { snapshot: Some(_), origin: Origin::Existing(_) | Origin::Adopt(_), .. }) => Some(("snapshot", "a disk that already exists holds its own data")),
            Self::Snapshot(DiskSnapshot { source: SnapshotSource::Machine(_), origin: Origin::Create, .. }) => Some(("source", "a new snapshot captures a disk")),
            _ => None,
        }
    }

    #[must_use]
    pub fn compatible_with(self, source: ProviderLocation<'_>, target: ProviderLocation<'_>) -> bool {
        match (source, target) {
            (ProviderLocation::Aws { region, zone }, ProviderLocation::Aws { region: owner, zone: other }) =>
                region == owner && (!matches!(self, Self::Disk(_)) || zone.zip(other).is_none_or(|(left, right)| left == right || left.starts_with(region) != right.starts_with(region))),
            (ProviderLocation::Azure { subscription, region, zone }, ProviderLocation::Azure { subscription: account, region: owner, zone: other }) =>
                subscription.eq_ignore_ascii_case(account) && region.eq_ignore_ascii_case(owner) && (!matches!(self, Self::Disk(_)) || zone == other),
            (ProviderLocation::Digitalocean { region }, ProviderLocation::Digitalocean { region: owner }) => region.zip(owner).is_none_or(|(left, right)| left == right),
            (ProviderLocation::Google { project, zone }, ProviderLocation::Google { project: account, zone: other }) =>
                project == account && (matches!(self, Self::Snapshot(_) | Self::Image(_)) || zone == other),
            (ProviderLocation::Incus { endpoint, project }, ProviderLocation::Incus { endpoint: owner, project: account }) => endpoint == owner && project == account,
            _ => false,
        }
    }

    #[must_use]
    pub const fn credential_scope(self) -> Option<&'environment VariableName> {
        match self {
            Self::Disk(spec) => spec.credential.as_ref(),
            Self::Snapshot(spec) => spec.credential.as_ref(),
            Self::Address(spec) => spec.credential.as_ref(),
            Self::Image(_) => None,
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
    pub const fn origin(self) -> &'environment Origin {
        match self {
            Self::Disk(Disk { origin, .. }) | Self::Snapshot(DiskSnapshot { origin, .. }) | Self::Address(ReservedAddress { origin, .. }) | Self::Image(Image { origin, .. }) => origin,
        }
    }

    #[must_use]
    pub fn dependency(self) -> Option<Address> {
        match self {
            Self::Disk(Disk { snapshot: Some(snapshot), .. }) => Some(Address::from(snapshot)),
            Self::Snapshot(DiskSnapshot { source: SnapshotSource::Disk(disk), .. }) => Some(Address::from(disk)),
            Self::Disk(_) | Self::Snapshot(_) | Self::Address(_) | Self::Image(_) => None,
        }
    }

    #[must_use]
    pub const fn machine(self) -> Option<&'environment Id<{ Kind::Machine }>> {
        match self {
            Self::Disk(Disk { on, .. })
            | Self::Address(ReservedAddress { on, .. })
            | Self::Snapshot(DiskSnapshot { source: SnapshotSource::Machine(on), .. })
            | Self::Image(Image { machine: on, .. }) => Some(on),
            Self::Snapshot(DiskSnapshot { source: SnapshotSource::Disk(_), .. }) => None,
        }
    }

    #[must_use]
    pub const fn attachment(self) -> Option<&'environment Id<{ Kind::Machine }>> {
        match self {
            Self::Disk(Disk { on, detached: false, .. }) | Self::Address(ReservedAddress { on, detached: false, .. }) => Some(on),
            Self::Disk(_) | Self::Address(_) | Self::Snapshot(_) | Self::Image(_) => None,
        }
    }

    const fn holder(self) -> &'static str {
        match self {
            Self::Disk(_) | Self::Address(_) => "on",
            Self::Snapshot(_) => "source",
            Self::Image(_) => "machine",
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
    #[schemars(description = "Snapshot whose contents a new disk starts with.")]
    pub snapshot: Option<Id<{ Kind::Snapshot }>> = None,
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

#[record]
#[schemars(description = "Position at which the provider attaches the disk.")]
pub enum DiskSlot {
    Device(String),
    Lun(u32),
}

#[record]
#[schemars(description = "Azure resource group or Incus storage pool that holds the disk.")]
pub enum DiskPlacement {
    ResourceGroup(String),
    StoragePool(String),
}

#[record]
#[schemars(description = "Point-in-time copy of a disk.", transform = builder(&["id", "source"]))]
pub struct DiskSnapshot {
    pub id: Id<{ Kind::Snapshot }>,
    pub source: SnapshotSource,
    #[schemars(description = "Credential variable prefix for the snapshot. Omit to use the account selected by `source`.")]
    pub credential: Option<VariableName> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

#[record]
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
    pub interface: Option<String> = None,
    #[schemars(description = "Azure resource group for the public address. Omit elsewhere.")]
    pub resource_group: Option<String> = None,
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
    let offered = |asset: Asset<'_>| {
        let offering = scope.machine(asset.machine()?)?.capacity.offering().filter(|offering| offering.assets.contains(&asset.address().kind()))?;
        Some((asset.credential_scope().or(offering.scope.credential).cloned(), offering))
    };
    let looped = &cycles(assets.iter().filter_map(|(address, asset)| assets.get_key_value(&asset.dependency()?).map(|(target, _)| (address, target))));
    let refused = scope.environment.asset_sites().flat_map(|(at, asset)| {
        let address = asset.address();
        let held = offered(asset);
        let unheld = asset.machine().and_then(|id| match scope.machine(id) {
            None => scope.absent(id),
            Some(machine) => held.is_none().then(|| format!("{} has no `{address}`", machine.capacity)),
        });
        let source = asset.dependency().and_then(|dependency| {
            let Some(&source) = assets.get(&dependency) else { return scope.absent(dependency) };
            let place = source.dependency().map_or(Some(source), |target| assets.get(&target).copied());
            let apart = held
                .as_ref()
                .zip(place.and_then(offered))
                .is_some_and(|((credential, offering), (owner, from))| *credential != owner || !source.compatible_with(from.scope.location, offering.scope.location));
            let circular = looped.contains(&address).then(|| format!("`{address}` is made from itself"));
            circular.or_else(|| apart.then(|| format!("`{dependency}` is at another provider, account or location than `{address}`")))
        });
        let foreign = asset.attachment().zip(held.as_ref()).filter(|(_, (credential, offering))| credential.as_ref() != offering.scope.credential);
        let foreign = foreign.map(|(on, _)| ("credential", format!("`{address}` attaches to `{on}`, so it is in the account of that machine")));
        let options = held.iter().flat_map(|(_, offering)| asset.options().filter(|(_, option)| !offering.options.contains(option)));
        let options = options.map(|(field, _)| (field, format!("`{address}` takes no such option at its provider"))).collect_vec();
        let unstated = asset.unstated().map(|(field, reason)| (field, reason.to_owned()));
        let origin = if matches!(asset, Asset::Disk(_)) { "snapshot" } else { "source" };
        let faults = [unheld.map(|reason| (asset.holder(), reason)), source.map(|reason| (origin, reason)), foreign, unstated];
        faults.into_iter().flatten().chain(options).map(move |(field, reason)| at.key(field).refuse(reason))
    });
    refused.collect()
}
