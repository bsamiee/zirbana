use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::contract::builder;
use crate::definition::{Lookup, Occurrences, cycles, duplicates, unhonored};
use crate::environment::Environment;
use crate::error::{By, Field, Refusal, Subject, grouped};
use crate::identity::{Id, Kind};
use crate::machine::{Capacity, ProviderScope};
use crate::measure::Size;
use crate::names::{Name, VariableName};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum AssetKey {
    #[display("disk {_0}")]
    Disk(Name),
    #[display("snapshot {_0}")]
    Snapshot(Name),
    #[display("reserved address {_0}")]
    Address(Name),
    #[display("machine image {_0}")]
    Image(Name),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(transparent)]
#[schemars(rename = "MachineAssets")]
pub struct Inventory(pub Vec<Asset>);

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum Asset {
    #[schemars(transform = builder(&["name", "scope", "source"]))]
    Disk(Disk),
    #[serde(rename = "diskSnapshot")]
    #[schemars(transform = builder(&["name", "source"]))]
    Snapshot(DiskSnapshot),
    #[serde(rename = "reservedAddress")]
    #[schemars(transform = builder(&["name", "scope", "source"]))]
    Address(ReservedAddress),
    #[serde(rename = "machineImage")]
    #[schemars(transform = builder(&["name", "machine"]))]
    Image(MachineImage),
}

impl Asset {
    #[must_use]
    pub const fn credential_scope(&self) -> Option<&VariableName> {
        match self {
            Self::Disk(spec) => spec.credential.as_ref(),
            Self::Snapshot(DiskSnapshot { source: SnapshotSource::AdoptSnapshot { credential, .. }, .. }) => credential.as_ref(),
            Self::Address(spec) => spec.credential.as_ref(),
            Self::Snapshot(_) | Self::Image(_) => None,
        }
    }

    #[must_use]
    pub fn key(&self) -> AssetKey {
        match self {
            Self::Disk(spec) => AssetKey::Disk(spec.name.clone()),
            Self::Snapshot(spec) => AssetKey::Snapshot(spec.name.clone()),
            Self::Address(spec) => AssetKey::Address(spec.name.clone()),
            Self::Image(spec) => AssetKey::Image(spec.name.clone()),
        }
    }

    #[must_use]
    pub fn dependency(&self) -> Option<AssetKey> {
        match self {
            Self::Disk(Disk { source: DiskSource::Restore { snapshot, .. }, .. }) => Some(AssetKey::Snapshot(snapshot.clone())),
            Self::Snapshot(DiskSnapshot { source: SnapshotSource::CopyDisk { disk }, .. }) => Some(AssetKey::Disk(disk.clone())),
            Self::Disk(_) | Self::Snapshot(_) | Self::Address(_) | Self::Image(_) => None,
        }
    }

    #[must_use]
    pub const fn scope(&self) -> Option<&Id<{ Kind::Machine }>> {
        match self {
            Self::Disk(Disk { scope, .. })
            | Self::Snapshot(DiskSnapshot { source: SnapshotSource::AdoptSnapshot { scope, .. }, .. })
            | Self::Address(ReservedAddress { scope, .. })
            | Self::Image(MachineImage { machine: scope, .. }) => Some(scope),
            Self::Snapshot(DiskSnapshot { source: SnapshotSource::CopyDisk { .. }, .. }) => None,
        }
    }

    #[must_use]
    pub fn attachment(&self) -> Option<&Id<{ Kind::Machine }>> {
        match self {
            Self::Disk(disk) => disk.attachment.as_ref().map(|attachment| &attachment.machine),
            Self::Address(address) => address.attachment.as_ref().map(|attachment| &attachment.machine),
            Self::Snapshot(_) | Self::Image(_) => None,
        }
    }
}

impl Inventory {
    pub fn assets(&self) -> impl Iterator<Item = &Asset> { self.0.iter() }

    pub(crate) fn refusals(&self, environment: &Environment) -> Vec<Refusal> {
        let within = Subject::from(&environment.id);
        let assets = grouped::<_, _, Vec<_>>(self.assets().map(|asset| (asset.key(), [asset])));
        let machines = Occurrences::new(environment.machines.iter().map(|machine| (&machine.id, machine)));
        let unresolved = |key: &AssetKey, names: Subject| Refusal::Unresolved { subject: Subject::MachineAsset(key.clone()), names, within: Box::new(within.clone()) };
        let receipts = duplicates(self.assets().map(|asset| Subject::MachineAsset(asset.key())), within.clone());
        let scopes = assets.iter().flat_map(|(key, rows)| rows.iter().map(move |&asset| (key, asset))).flat_map(|(key, asset)| {
            let owner = asset.scope().and_then(|scope| match machines.get(scope) {
                Lookup::Found(machine) if matches!(machine.capacity, Capacity::Ssh(_) | Capacity::Hostinger(_)) || matches!((asset, &machine.capacity), (Asset::Address(_), Capacity::Incus(_))) =>
                    Some(unhonored(Subject::MachineAsset(key.clone()), if matches!(asset, Asset::Image(_)) { Field::Machine } else { Field::Scope }, By::AssetProvider, &within)),
                Lookup::Found(_) | Lookup::Ambiguous => None,
                Lookup::Missing => Some(unresolved(key, Subject::from(scope))),
            });
            let scope = |declared: &Asset| {
                let machine = machines.get(declared.scope()?).unique()?;
                let ProviderScope { credential, location } = machine.capacity.provider_scope()?;
                Some((declared.credential_scope().or(credential).cloned(), location))
            };
            let attachment = asset.attachment().and_then(|id| match (machines.get(id), scope(asset)) {
                (Lookup::Missing, _) => Some(unresolved(key, Subject::from(id))),
                (Lookup::Found(machine), Some((credential, location)))
                    if machine.capacity.provider_scope().is_none_or(|target| credential.as_ref() != target.credential || !location.compatible_with(target.location)) =>
                    Some(unhonored(Subject::MachineAsset(key.clone()), Field::Attachment, By::AssetLocality, &within)),
                _ => None,
            });
            let placement = asset.scope().and_then(|id| {
                let source = machines.get(id).unique()?;
                let field = match (asset, &source.capacity) {
                    (Asset::Disk(Disk { placement: Some(DiskPlacement::ResourceGroup(_)), .. }) | Asset::Address(ReservedAddress { resource_group: Some(_), .. }), Capacity::Azure(_))
                    | (Asset::Disk(Disk { placement: Some(DiskPlacement::StoragePool(_)), .. }), Capacity::Incus(_)) => None,
                    (Asset::Disk(Disk { placement: Some(_), .. }) | Asset::Address(ReservedAddress { resource_group: Some(_), .. }), _) => Some(Field::Place),
                    _ => None,
                }?;
                Some(unhonored(Subject::MachineAsset(key.clone()), field, By::AssetProvider, &within))
            });
            owner.into_iter().chain(attachment).chain(placement)
        });
        let dependencies = |rows: &[&Asset]| rows.iter().filter_map(|asset| asset.dependency()).collect::<Vec<_>>();
        let missing = assets.iter().flat_map(|(key, rows)| {
            dependencies(rows).into_iter().filter(|dependency| !assets.contains_key(dependency)).map(|dependency| unresolved(key, Subject::MachineAsset(dependency))).collect::<Vec<_>>()
        });
        let edges = assets.iter().filter_map(|(key, rows)| {
            let [asset] = rows.as_slice() else { return None };
            let target = asset.dependency()?;
            assets.get_key_value(&target).filter(|(_, candidates)| candidates.len() == 1).map(|(target, _)| (key, target))
        });
        let looped = cycles(edges).into_iter().map(|key| unhonored(Subject::MachineAsset(key.clone()), Field::Source, By::AssetCycle, &within));
        receipts.chain(scopes).chain(missing).chain(looped).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Disk {
    pub name: Name,
    #[schemars(description = "Machine capacity declaration identifying this disk's provider and location. The disk can outlive the machine.")]
    pub scope: Id<{ Kind::Machine }>,
    pub source: DiskSource,
    #[schemars(description = "Attach the disk to this machine after verifying native ownership and locality.")]
    pub attachment: Option<DiskAttachment>,
    pub placement: Option<DiskPlacement>,
    #[schemars(description = "Credential prefix for this disk. Omit to use the account selected by its scope.")]
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum DiskSource {
    #[schemars(transform = builder(&["size"]))]
    #[serde(rename = "newDisk")]
    New { size: Size },
    #[schemars(transform = builder(&["id"]))]
    #[serde(rename = "adoptDisk")]
    Adopt { id: String, size: Option<Size> },
    #[schemars(transform = builder(&["snapshot", "size"]))]
    #[serde(rename = "restoreDisk")]
    Restore { snapshot: Name, size: Size },
}

impl DiskSource {
    #[must_use]
    pub const fn size(&self) -> Option<Size> {
        match self {
            Self::New { size } | Self::Restore { size, .. } => Some(*size),
            Self::Adopt { size, .. } => *size,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskAttachment {
    pub machine: Id<{ Kind::Machine }>,
    pub slot: Option<DiskSlot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum DiskSlot {
    Device(String),
    Lun(u32),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum DiskPlacement {
    ResourceGroup(String),
    StoragePool(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskSnapshot {
    pub name: Name,
    pub source: SnapshotSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum SnapshotSource {
    #[schemars(transform = builder(&["disk"]))]
    CopyDisk { disk: Name },
    #[schemars(transform = builder(&["scope", "id"]))]
    AdoptSnapshot { scope: Id<{ Kind::Machine }>, id: String, credential: Option<VariableName> },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReservedAddress {
    pub name: Name,
    #[schemars(description = "Machine capacity identifying the provider and location of this address.")]
    pub scope: Id<{ Kind::Machine }>,
    pub source: AddressSource,
    pub attachment: Option<AddressAttachment>,
    #[schemars(description = "Azure resource group for the public address. Omit elsewhere.")]
    #[serde(rename = "resourceGroup")]
    pub resource_group: Option<String>,
    pub credential: Option<VariableName>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum AddressSource {
    #[schemars(transform = builder(&["family"]))]
    #[serde(rename = "allocateAddress")]
    Allocate { family: AddressFamily },
    #[schemars(transform = builder(&["id"]))]
    #[serde(rename = "adoptAddress")]
    Adopt { id: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AddressFamily {
    Ipv4,
    Ipv6,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddressAttachment {
    pub machine: Id<{ Kind::Machine }>,
    #[schemars(description = "Provider interface identity when the machine has no unique primary interface.")]
    pub interface: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MachineImage {
    pub name: Name,
    #[schemars(description = "A stopped machine whose boot image is captured.")]
    pub machine: Id<{ Kind::Machine }>,
}
