use std::collections::BTreeMap;

use itertools::{Either, Itertools};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::definition::{cycles, duplicates, unhonored};
use crate::contract::builder;
use crate::environment::Environment;
use crate::error::{By, Field, Refusal, Subject};
use crate::identity::{Id, Kind};
use crate::machine::Capacity;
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

#[derive(Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(transparent)]
pub struct MachineAssets(pub Vec<Asset>);

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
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
    pub fn credential_scope(&self) -> Option<&VariableName> {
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
            Self::Disk(Disk { source: DiskSource::RestoreDisk { snapshot, .. }, .. }) => Some(AssetKey::Snapshot(snapshot.clone())),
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

impl MachineAssets {
    pub fn assets(&self) -> impl Iterator<Item = &Asset> { self.0.iter() }

    pub(crate) fn refusals(&self, environment: &Environment) -> Vec<Refusal> {
        let within = Subject::from(&environment.id);
        let assets = self.assets().map(|asset| (asset.key(), asset)).collect::<BTreeMap<_, _>>();
        let machines = environment.machines.iter().map(|machine| (&machine.id, machine)).collect::<BTreeMap<_, _>>();
        let unresolved = |key: &AssetKey, names: Subject| Refusal::Unresolved { subject: Subject::MachineAsset(key.clone()), names, within: Box::new(within.clone()) };
        let receipts = duplicates(self.assets().map(|asset| Subject::MachineAsset(asset.key())), within.clone());
        let scopes = assets.iter().flat_map(|(key, asset)| {
            let owner = asset.scope().and_then(|scope| match (asset, machines.get(scope).map(|machine| &machine.capacity)) {
                (_, Some(Capacity::Ssh(_) | Capacity::Hostinger(_))) | (Asset::Address(_), Some(Capacity::Incus(_))) =>
                    Some(unhonored(Subject::MachineAsset(key.clone()), Field::Attachment, By::AssetProvider, &within)),
                (_, Some(_)) => None,
                (_, None) => Some(unresolved(key, Subject::from(scope))),
            });
            let attachment = asset.attachment().filter(|id| !machines.contains_key(id)).map(|id| unresolved(key, Subject::from(id)));
            owner.into_iter().chain(attachment)
        });
        let dependencies = assets.iter().filter_map(|(key, asset)| asset.dependency().map(|dependency| (key, dependency)));
        let (edges, unresolved): (Vec<_>, Vec<_>) = dependencies.partition_map(|(key, dependency)| match assets.get_key_value(&dependency) {
            Some((dependency, _)) => Either::Left((key, dependency)),
            None => Either::Right(unresolved(key, Subject::MachineAsset(dependency))),
        });
        let looped = cycles(edges).into_iter().map(|key| unhonored(Subject::MachineAsset(key.clone()), Field::Attachment, By::AssetCycle, &within));
        receipts.chain(scopes).chain(unresolved).chain(looped).collect()
    }
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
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

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum DiskSource {
    #[schemars(transform = builder(&["size"]))]
    NewDisk { size: Size },
    #[schemars(transform = builder(&["id"]))]
    AdoptDisk { id: String, size: Option<Size> },
    #[schemars(transform = builder(&["snapshot", "size"]))]
    RestoreDisk { snapshot: Name, size: Size },
}

impl DiskSource {
    #[must_use]
    pub const fn size(&self) -> Option<Size> {
        match self {
            Self::NewDisk { size } | Self::RestoreDisk { size, .. } => Some(*size),
            Self::AdoptDisk { size, .. } => *size,
        }
    }
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskAttachment {
    pub machine: Id<{ Kind::Machine }>,
    pub slot: Option<DiskSlot>,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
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

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskSnapshot {
    pub name: Name,
    pub source: SnapshotSource,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum SnapshotSource {
    #[schemars(transform = builder(&["disk"]))]
    CopyDisk { disk: Name },
    #[schemars(transform = builder(&["scope", "id"]))]
    AdoptSnapshot { scope: Id<{ Kind::Machine }>, id: String, credential: Option<VariableName> },
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReservedAddress {
    pub name: Name,
    #[schemars(description = "Machine capacity identifying the provider and location of this address.")]
    pub scope: Id<{ Kind::Machine }>,
    pub source: AddressSource,
    pub attachment: Option<AddressAttachment>,
    #[schemars(description = "Azure resource group for the public address. Omit elsewhere.")]
    pub resource_group: Option<String>,
    pub credential: Option<VariableName>,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum AddressSource {
    #[schemars(transform = builder(&["family"]))]
    AllocateAddress { family: AddressFamily },
    #[schemars(transform = builder(&["id"]))]
    AdoptAddress { id: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AddressFamily {
    Ipv4,
    Ipv6,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddressAttachment {
    pub machine: Id<{ Kind::Machine }>,
    #[schemars(description = "Provider interface identity when the machine has no unique primary interface.")]
    pub interface: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MachineImage {
    pub name: Name,
    #[schemars(description = "A stopped machine whose boot image is captured.")]
    pub machine: Id<{ Kind::Machine }>,
}
