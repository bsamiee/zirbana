use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::contract::builder;
use crate::definition::{Lookup, Occurrences, cycles, duplicates, unhonored};
use crate::environment::Environment;
use crate::errors::{By, Field, Refusal, Subject, grouped};
use crate::identity::{Id, Kind};
use crate::machine::{Capacity, ProviderLocation, ProviderScope};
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
    pub fn compatible_with(&self, source: ProviderLocation<'_>, target: ProviderLocation<'_>) -> bool {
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
        let unique_asset = |target: AssetKey| match assets.get(&target).map(Vec::as_slice) {
            Some(&[single]) => Some(single),
            _ => None,
        };
        let reject = |key: &AssetKey, field: Field, by: By| unhonored(Subject::MachineAsset(key.clone()), field, by, &within);
        let resolved_scope = |declared: &Asset| {
            let machine = machines.get(declared.scope()?).unique()?;
            supports(declared, &machine.capacity).then_some(())?;
            let ProviderScope { credential, location } = machine.capacity.provider_scope()?;
            Some((&machine.capacity, declared.credential_scope().or(credential).cloned(), location))
        };
        let receipts = duplicates(self.assets().map(|asset| Subject::MachineAsset(asset.key())), within.clone());
        let scopes = assets.iter().flat_map(|(key, rows)| rows.iter().map(move |&asset| (key, asset))).flat_map(|(key, asset)| {
            let owner = asset.scope().and_then(|scope| match machines.get(scope) {
                Lookup::Found(machine) if !supports(asset, &machine.capacity) => Some(reject(key, if matches!(asset, Asset::Image(_)) { Field::Machine } else { Field::Scope }, By::AssetProvider)),
                Lookup::Found(_) | Lookup::Ambiguous => None,
                Lookup::Missing => Some(unresolved(key, Subject::from(scope))),
            });
            let origin = resolved_scope(asset);
            let attachment = asset.attachment().and_then(|id| match (machines.get(id), origin.as_ref()) {
                (Lookup::Missing, _) => Some(unresolved(key, Subject::from(id))),
                (Lookup::Found(machine), Some((_, credential, location)))
                    if machine.capacity.provider_scope().is_none_or(|target| credential.as_ref() != target.credential || !asset.compatible_with(*location, target.location)) =>
                    Some(reject(key, Field::Attachment, By::AssetLocality)),
                _ => None,
            });
            let source_locality = asset.dependency().and_then(unique_asset).and_then(|source| {
                let Asset::Snapshot(_) = source else { return None };
                let (_, credential, location) = origin.as_ref()?;
                let scope = source.dependency().map_or(Some(source), unique_asset)?;
                let (_, previous, from) = resolved_scope(scope)?;
                (credential != &previous || !source.compatible_with(from, *location)).then(|| reject(key, Field::Source, By::AssetLocality))
            });
            let unsupported = origin.as_ref().map_or([None, None, None], |(capacity, _, _)| {
                let placement = match (asset, *capacity) {
                    (Asset::Disk(Disk { placement: Some(DiskPlacement::ResourceGroup(_)), .. }) | Asset::Address(ReservedAddress { resource_group: Some(_), .. }), Capacity::Azure(_))
                    | (Asset::Disk(Disk { placement: Some(DiskPlacement::StoragePool(_)), .. }), Capacity::Incus(_)) => None,
                    (Asset::Disk(Disk { placement: Some(_), .. }) | Asset::Address(ReservedAddress { resource_group: Some(_), .. }), _) => Some(Field::Place),
                    _ => None,
                };
                let attachment_option = match (asset, *capacity) {
                    (Asset::Disk(Disk { attachment: Some(DiskAttachment { slot: Some(DiskSlot::Lun(_)), .. }), .. }), Capacity::Aws(_) | Capacity::Google(_) | Capacity::Incus(_))
                    | (Asset::Disk(Disk { attachment: Some(DiskAttachment { slot: Some(DiskSlot::Device(_)), .. }), .. }), Capacity::Azure(_))
                    | (
                        Asset::Disk(Disk { attachment: Some(DiskAttachment { slot: Some(_), .. }), .. })
                        | Asset::Address(ReservedAddress { attachment: Some(AddressAttachment { interface: Some(_), .. }), .. }),
                        Capacity::Digitalocean(_),
                    ) => Some(Field::Attachment),
                    _ => None,
                };
                let address_family = match (asset, *capacity) {
                    (Asset::Address(ReservedAddress { source: AddressSource::Allocate { family: AddressFamily::Ipv6 }, .. }), Capacity::Aws(_) | Capacity::Google(_)) => Some(Field::Source),
                    _ => None,
                };
                [placement, attachment_option, address_family].map(|maybe_field| maybe_field.map(|field| reject(key, field, By::AssetProvider)))
            });
            [owner, attachment, source_locality].into_iter().chain(unsupported).flatten()
        });
        let table = &assets;
        let report_missing = &unresolved;
        let missing = table.iter().flat_map(move |(key, rows)| {
            rows.iter().filter_map(move |asset| {
                let dependency = asset.dependency()?;
                (!table.contains_key(&dependency)).then(|| report_missing(key, Subject::MachineAsset(dependency)))
            })
        });
        let edges = assets.iter().filter_map(|(key, rows)| {
            let [asset] = rows.as_slice() else { return None };
            let target = asset.dependency()?;
            assets.get_key_value(&target).filter(|(_, candidates)| candidates.len() == 1).map(|(target, _)| (key, target))
        });
        let looped = cycles(edges).into_iter().map(|key| reject(key, Field::Source, By::AssetCycle));
        receipts.chain(scopes).chain(missing).chain(looped).collect()
    }
}

const fn supports(asset: &Asset, capacity: &Capacity) -> bool {
    !matches!(capacity, Capacity::Ssh(_) | Capacity::Hostinger(_)) && !matches!((asset, capacity), (Asset::Address(_), Capacity::Incus(_)))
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
