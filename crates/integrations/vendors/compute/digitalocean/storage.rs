use core::fmt;
use core::net::IpAddr;
use core::num::NonZero;

use itertools::Itertools;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_document::provider::digitalocean::Server;

use super::{DigitalOceanAction, Links, action_request, assign_tag, execute, owns, read, tagged};
use crate::account::Provider;
use crate::compute::assets::{Attachment, Change, Details, Identity, Kind, Lookup, Object, Receipt, Resource, gibibytes, resource};
use crate::compute::{ALLOCATION_LABEL, droplet_tag, lifecycle};
use crate::digitalocean::{Api, missing};
use crate::error::{VendorsError, sdk};

// --- [MODELS] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(in crate::compute) enum VolumeChange {
    Attach { droplet_id: NonZero<u64> },
    Detach { droplet_id: NonZero<u64> },
    Resize { size_gigabytes: NonZero<u64> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub(in crate::compute) enum SnapshotId {
    #[display("{_0}")]
    Droplet(NonZero<u64>),
    #[display("{_0}")]
    Volume(Uuid),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SnapshotKind {
    Droplet,
    Volume,
}

#[derive(Deserialize)]
pub(in crate::compute) struct Volume {
    pub id: Uuid,
    name: Option<String>,
    pub size_gigabytes: Option<NonZero<u64>>,
    pub droplet_ids: Option<Vec<NonZero<u64>>>,
    pub tags: Option<Vec<String>>,
    region: Option<Region>,
}

#[derive(Deserialize)]
struct Region {
    slug: String,
}

#[derive(Deserialize)]
pub(in crate::compute) struct Snapshot {
    pub id: String,
    name: String,
    resource_id: String,
    resource_type: SnapshotKind,
    min_disk_size: Option<NonZero<u64>>,
    tags: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct VolumeResponse {
    volume: Volume,
}

#[derive(Deserialize)]
struct Volumes {
    volumes: Vec<Volume>,
}

#[derive(Deserialize)]
struct SnapshotResponse {
    snapshot: Snapshot,
}

#[derive(Deserialize)]
struct Snapshots {
    snapshots: Vec<Snapshot>,
}

// --- [VOLUMES] -------------------------------------------------------------------------

pub(in crate::compute) async fn volume(api: &Api, id: Uuid) -> Result<Option<Volume>, VendorsError> {
    api.find::<VolumeResponse>(["volumes", &id.to_string()])
        .await?
        .map(|answer| (answer.volume.id == id).then_some(answer.volume).ok_or_else(|| missing("observe a block volume", format_args!("volume {id}"))))
        .transpose()
}

pub(in crate::compute) async fn recover_volume(api: &Api, name: &str, region: &str, ownership: &str) -> Result<Option<Volume>, VendorsError> {
    let operation = "recover a block volume";
    let volumes = api.list(["volumes"], [("name", name), ("region", region)], |rows: Volumes| rows.volumes).await?;
    let candidate = volumes
        .into_iter()
        .filter(|volume| volume.name.as_deref() == Some(name) && volume.region.as_ref().is_some_and(|found| found.slug == region))
        .at_most_one()
        .map_err(|_| sdk(PROVIDER, operation)(format!("multiple volumes named {name} in {region}")))?;
    candidate
        .map(|found| {
            ensure_owner(found.tags.as_deref(), ownership, found.id)?;
            Ok(found)
        })
        .transpose()
}

pub(in crate::compute) async fn create_volume(api: &Api, name: &str, region: &str, size: NonZero<u64>, source: Option<Uuid>, ownership: &str) -> Result<Uuid, VendorsError> {
    let operation = "create a block volume";
    let body = match source {
        Some(id) => {
            let held = snapshot(api, SnapshotId::Volume(id)).await?.ok_or_else(|| missing(operation, format_args!("snapshot {id}")))?;
            let minimum = held.min_disk_size.ok_or_else(|| missing(operation, format_args!("minimum size for snapshot {id}")))?;
            (size >= minimum).then_some(()).ok_or_else(|| sdk(PROVIDER, operation)(format!("snapshot {id} requires at least {minimum} GiB")))?;
            serde_json::json!({ "name": name, "region": region, "tags": [ownership], "snapshot_id": id, "size_gigabytes": size })
        }
        None => serde_json::json!({ "name": name, "region": region, "tags": [ownership], "size_gigabytes": size }),
    };
    let found = api.write::<VolumeResponse>(Method::POST, ["volumes"], &body).await?.volume;
    (found.name.as_deref() == Some(name) && found.region.as_ref().is_some_and(|location| location.slug == region))
        .then_some(found.id)
        .ok_or_else(|| missing(operation, format_args!("new volume {name} in {region}")).unconfirmed())
}

pub(in crate::compute) async fn adopt_volume(api: &Api, id: Uuid, ownership: &str) -> Result<(), VendorsError> {
    let held = existing(api, id, "adopt a block volume").await?;
    if tagged(held.tags.as_deref().unwrap_or_default(), ownership, format_args!("volume {id}"))? { Ok(()) } else { assign_tag(api, ownership, "volume", id).await }
}

pub(in crate::compute) async fn change_volume(api: &Api, id: Uuid, change: VolumeChange, ownership: &str) -> Result<Option<DigitalOceanAction>, VendorsError> {
    let operation = "change a block volume";
    let held = existing(api, id, operation).await?;
    ensure_owner(held.tags.as_deref(), ownership, id)?;
    let attached = |droplet| held.droplet_ids.as_deref().map(|ids| ids.contains(&droplet)).ok_or_else(|| missing(operation, "attached Droplets"));
    let change = match change {
        VolumeChange::Attach { droplet_id } => (!attached(droplet_id)?).then_some(change),
        VolumeChange::Detach { droplet_id } => attached(droplet_id)?.then_some(change),
        VolumeChange::Resize { size_gigabytes } => {
            let size = held.size_gigabytes.ok_or_else(|| missing(operation, "current volume size"))?;
            (size_gigabytes >= size).then_some(()).ok_or_else(|| sdk(PROVIDER, operation)(format!("volume {id} cannot shrink from {size} to {size_gigabytes} GiB")))?;
            (size_gigabytes != size).then_some(change)
        }
    };
    match change {
        None => Ok(None),
        Some(change) => {
            #[derive(Serialize)]
            struct Request<'attachment> {
                #[serde(flatten)]
                change: VolumeChange,
                region: &'attachment str,
            }
            let region = held.region.as_ref().ok_or_else(|| missing(operation, "volume region"))?;
            action_request(api, &["volumes", &id.to_string(), "actions"], &Request { change, region: &region.slug }).await.map(Some)
        }
    }
}

pub(in crate::compute) async fn remove_volume(api: &Api, id: Uuid, ownership: &str) -> Result<(), VendorsError> {
    match volume(api, id).await? {
        None => Ok(()),
        Some(held) => {
            ensure_owner(held.tags.as_deref(), ownership, id)?;
            held.droplet_ids
                .as_deref()
                .is_some_and(<[_]>::is_empty)
                .then_some(())
                .ok_or_else(|| sdk(PROVIDER, "retire a detached volume")(format!("volume {id} is attached or attachments are unreported")))?;
            api.remove(["volumes", &id.to_string()]).await
        }
    }
}

async fn existing(api: &Api, id: Uuid, operation: &'static str) -> Result<Volume, VendorsError> { volume(api, id).await?.ok_or_else(|| missing(operation, format_args!("volume {id}"))) }

// --- [SNAPSHOTS] -----------------------------------------------------------------------

pub(in crate::compute) async fn create_volume_snapshot(api: &Api, id: Uuid, name: &str, volume_owner: &str, snapshot_owner: &str) -> Result<Snapshot, VendorsError> {
    let operation = "snapshot a block volume";
    let held = existing(api, id, operation).await?;
    ensure_owner(held.tags.as_deref(), volume_owner, id)?;
    let body = serde_json::json!({ "name": name, "tags": [snapshot_owner] });
    let found = api.write::<SnapshotResponse>(Method::POST, ["volumes", &id.to_string(), "snapshots"], &body).await?.snapshot;
    (found.resource_id.parse::<Uuid>().ok() == Some(id) && found.name == name && found.resource_type == SnapshotKind::Volume)
        .then_some(found)
        .ok_or_else(|| missing(operation, format_args!("snapshot {name} for volume {id}")).unconfirmed())
}

pub(in crate::compute) async fn recover_volume_snapshot(api: &Api, source: Uuid, name: &str, snapshot_owner: &str) -> Result<Option<Uuid>, VendorsError> {
    let operation = "recover a block volume snapshot";
    let snapshots = api.list(["volumes", &source.to_string(), "snapshots"], [], |rows: Snapshots| rows.snapshots).await?;
    snapshots
        .into_iter()
        .filter(|snapshot| snapshot.resource_type == SnapshotKind::Volume && snapshot.resource_id.parse::<Uuid>().ok() == Some(source) && snapshot.name == name)
        .at_most_one()
        .map_err(|_| sdk(PROVIDER, operation)(format!("volume {source} has multiple snapshots named {name}")))?
        .map(|found| {
            ensure_owner(found.tags.as_deref(), snapshot_owner, &found.id)?;
            found.id.parse().map_err(sdk(PROVIDER, operation))
        })
        .transpose()
}

pub(in crate::compute) async fn capture_image(api: &Api, droplet: NonZero<u64>, name: &str, ownership: &str) -> Result<DigitalOceanAction, VendorsError> {
    execute(api, droplet, ownership, &serde_json::json!({ "type": "snapshot", "name": name })).await
}

pub(in crate::compute) async fn recover_image(api: &Api, droplet: NonZero<u64>, name: &str, ownership: &str) -> Result<Option<NonZero<u64>>, VendorsError> {
    #[derive(Deserialize)]
    struct DropletSnapshot {
        id: NonZero<u64>,
        name: String,
        #[serde(rename = "type")]
        kind: String,
    }
    #[derive(Deserialize)]
    struct DropletSnapshots {
        snapshots: Vec<DropletSnapshot>,
    }

    let operation = "recover a Droplet snapshot";
    let source = read(api, droplet).await?.ok_or_else(|| missing(operation, format_args!("Droplet {droplet}")))?;
    owns(&source, ownership)?;
    let snapshots = api.list(["droplets", &droplet.to_string(), "snapshots"], [], |rows: DropletSnapshots| rows.snapshots).await?;
    snapshots
        .into_iter()
        .filter(|snapshot| snapshot.kind == "snapshot" && snapshot.name == name)
        .map(|snapshot| snapshot.id)
        .unique()
        .at_most_one()
        .map_err(|_| sdk(PROVIDER, operation)(format!("Droplet {droplet} has multiple snapshots named {name}")))
}

pub(in crate::compute) async fn snapshot(api: &Api, id: SnapshotId) -> Result<Option<Snapshot>, VendorsError> {
    let expected = id.to_string();
    let kind = match id {
        SnapshotId::Droplet(_) => SnapshotKind::Droplet,
        SnapshotId::Volume(_) => SnapshotKind::Volume,
    };
    let found = api.find::<SnapshotResponse>(["snapshots", &expected]).await?;
    found
        .map(|found| (found.snapshot.id == expected && found.snapshot.resource_type == kind).then_some(found.snapshot).ok_or_else(|| missing("observe the snapshot", format_args!("snapshot {id}"))))
        .transpose()
}

pub(in crate::compute) async fn remove_snapshot(api: &Api, id: SnapshotId, ownership: Uuid) -> Result<(), VendorsError> {
    match snapshot(api, id).await? {
        None => Ok(()),
        Some(held) => {
            (snapshot_owner(&held) == Some(ownership)).then_some(()).ok_or_else(|| sdk(PROVIDER, "match the snapshot owner")(format!("snapshot {id} does not belong to allocation {ownership}")))?;
            api.remove(["snapshots", &id.to_string()]).await
        }
    }
}

fn ensure_owner(tags: Option<&[String]>, ownership: &str, asset: impl fmt::Display) -> Result<(), VendorsError> {
    tagged(tags.unwrap_or_default(), ownership, &asset)?.then_some(()).ok_or_else(|| sdk(PROVIDER, "match the asset owner")(format!("asset {asset} does not carry tag {ownership}")))
}

// --- [ADDRESSES] -----------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(in crate::compute) enum AddressFamily {
    Ipv4 { project: Option<Uuid> },
    Ipv6,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(in crate::compute) enum ReservedAddressAssignment {
    Assign { droplet_id: NonZero<u64> },
    Unassign,
}

#[derive(Deserialize)]
struct AddressResponse {
    #[serde(alias = "reserved_ipv6")]
    reserved_ip: Address,
    links: Option<Links>,
}

#[derive(Deserialize)]
pub(in crate::compute) struct Address {
    pub ip: IpAddr,
    region: Option<Region>,
    region_slug: Option<String>,
    droplet: Option<Assignee>,
}

#[derive(Deserialize)]
struct Assignee {
    id: NonZero<u64>,
}

impl Address {
    pub(in crate::compute) fn region(&self) -> Option<&str> { self.region_slug.as_deref().or_else(|| self.region.as_ref().map(|region| region.slug.as_str())) }

    pub(in crate::compute) fn assigned_to(&self) -> Option<NonZero<u64>> { self.droplet.as_ref().map(|droplet| droplet.id) }
}

pub(in crate::compute) async fn reserve_address(api: &Api, region: &str, family: AddressFamily) -> Result<(IpAddr, Option<DigitalOceanAction>), VendorsError> {
    let (path, body) = match family {
        AddressFamily::Ipv4 { project: Some(project) } => ("reserved_ips", serde_json::json!({ "region": region, "project_id": project })),
        AddressFamily::Ipv4 { project: None } => ("reserved_ips", serde_json::json!({ "region": region })),
        AddressFamily::Ipv6 => ("reserved_ipv6", serde_json::json!({ "region_slug": region })),
    };
    let found = api.write::<AddressResponse>(Method::POST, [path], &body).await?;
    let ip = found.reserved_ip.ip;
    let action = found.links.and_then(|links| links.action("reserve"));
    (address_path(ip) == path).then_some((ip, action)).ok_or_else(|| missing("reserve an address", "an address of the requested family").unconfirmed())
}

pub(in crate::compute) async fn find_address(api: &Api, ip: IpAddr) -> Result<Option<Address>, VendorsError> {
    api.find::<AddressResponse>([address_path(ip), &ip.to_string()])
        .await?
        .map(|found| (found.reserved_ip.ip == ip).then_some(found.reserved_ip).ok_or_else(|| missing("observe the reserved address", ip)))
        .transpose()
}

pub(in crate::compute) async fn set_address_assignment(api: &Api, address: IpAddr, assignment: ReservedAddressAssignment) -> Result<DigitalOceanAction, VendorsError> {
    action_request(api, &[address_path(address), &address.to_string(), "actions"], &assignment).await
}

const fn address_path(address: IpAddr) -> &'static str {
    match address {
        IpAddr::V4(_) => "reserved_ips",
        IpAddr::V6(_) => "reserved_ipv6",
    }
}

// --- [ASSETS] --------------------------------------------------------------------------

pub(in crate::compute) async fn find(api: &Api, spec: &Server, object: Object<'_>, lookup: Lookup<'_>) -> Result<Option<Resource>, VendorsError> {
    let provider = Provider::Digitalocean;
    match (object, lookup) {
        (Object::Disk, Lookup::Native(id)) => {
            let id = id.parse().map_err(sdk(provider, "decode the block volume ID"))?;
            volume(api, id).await?.map(disk).transpose()
        }
        (Object::Disk, Lookup::Attempt(attempt)) => {
            let region = region(spec)?;
            recover_volume(api, &owned_name(attempt), region, &droplet_tag(attempt)).await?.map(disk).transpose()
        }
        (Object::Snapshot { .. }, Lookup::Native(id)) => {
            let id = id.parse().map_err(sdk(provider, "decode the volume snapshot ID"))?;
            let observed = snapshot(api, SnapshotId::Volume(id)).await?;
            Ok(observed.map(|snapshot| resource(&snapshot.id, &snapshot.id, true, Details::Snapshot).owned(snapshot_owner(&snapshot))))
        }
        (Object::Snapshot { disk: Some(disk) }, Lookup::Attempt(attempt)) => {
            let id = disk.id.parse().map_err(sdk(provider, "decode the source volume ID"))?;
            Ok(recover_volume_snapshot(api, id, &owned_name(attempt), &droplet_tag(attempt)).await?.map(|id| {
                let id = id.to_string();
                resource(&id, &id, true, Details::Snapshot).owned(Some(attempt))
            }))
        }
        (Object::Snapshot { disk: None } | Object::Image { machine: None } | Object::Address, Lookup::Attempt(_)) => Ok(None),
        (Object::Image { .. }, Lookup::Native(id)) => {
            let id = id.parse().map_err(sdk(provider, "decode the Droplet image ID"))?;
            let observed = snapshot(api, SnapshotId::Droplet(id)).await?;
            Ok(observed.map(|snapshot| resource(&snapshot.id, &snapshot.id, true, Details::Image).owned(snapshot_owner(&snapshot))))
        }
        (Object::Image { machine: Some(machine) }, Lookup::Attempt(attempt)) => {
            let id = machine.id.parse().map_err(sdk(provider, "decode the Droplet ID"))?;
            let owner = machine.allocation.ok_or_else(|| sdk(provider, "recover a Droplet image")("the source Droplet has no recorded owner"))?;
            Ok(recover_image(api, id, &owned_name(attempt), &droplet_tag(owner)).await?.map(|id| {
                let id = id.to_string();
                resource(&id, &id, true, Details::Image).owned(Some(attempt))
            }))
        }
        (Object::Address, Lookup::Native(id)) => {
            let id = id.parse().map_err(sdk(provider, "decode the reserved IP"))?;
            find_address(api, id)
                .await?
                .map(|native| {
                    ensure_address_region(spec, &native)?;
                    let assigned = native.assigned_to().map(|droplet| Attachment { machine: droplet.to_string(), interface: None });
                    let ip = native.ip.to_string();
                    Ok(resource(&ip, &ip, true, Details::Address { ip: Some(native.ip), assigned: assigned.into_iter().collect() }))
                })
                .transpose()
        }
    }
}

pub(in crate::compute) async fn change(api: &Api, spec: &Server, change: Change<'_>, attempt: Uuid) -> Result<Receipt, VendorsError> {
    let provider = Provider::Digitalocean;
    let rejected = |reason| sdk(provider, "interpret the block storage request")(reason);
    let native_id = |id: &str| id.parse::<Uuid>().map_err(sdk(provider, "decode a block volume ID"));
    let volume_id = |identity: &Identity| {
        let id = native_id(&identity.id)?;
        (id == native_id(&identity.immutable)?).then_some(id).ok_or_else(|| rejected("the block volume differs from its recorded identity"))
    };
    let machine_id = |id: &str, immutable: &str| {
        (id == immutable).then_some(()).ok_or_else(|| rejected("the Droplet does not match its recorded identity"))?;
        id.parse::<NonZero<u64>>().map_err(sdk(provider, "decode the Droplet ID"))
    };
    let address_id = |identity: &Identity| {
        let id = identity.id.parse::<IpAddr>().map_err(sdk(provider, "decode the reserved IP"))?;
        let immutable = identity.immutable.parse::<IpAddr>().map_err(sdk(provider, "decode the reserved IP"))?;
        (id == immutable).then_some(id).ok_or_else(|| rejected("the reserved IP differs from its recorded identity"))
    };
    let tag = |owner: Option<Uuid>| owner.map(droplet_tag).ok_or_else(|| rejected("the resource has no recorded ownership"));
    let changed = |id: &str, action: Option<DigitalOceanAction>| Receipt { id: Some(id.to_owned()), native: action.map(lifecycle::Receipt::Digitalocean) };
    match change {
        Change::CreateDisk { size, snapshot } => {
            let location = region(spec)?;
            let name = owned_name(attempt);
            let owner = droplet_tag(attempt);
            let size = gibibytes(provider, size)?.into();
            let snapshot = snapshot.map(volume_id).transpose()?;
            let id = create_volume(api, &name, location, size, snapshot, &owner).await?;
            Ok(Receipt::identified(id.to_string()))
        }
        Change::AdoptDisk { disk } => {
            adopt_volume(api, volume_id(disk)?, &droplet_tag(attempt)).await?;
            Ok(Receipt::identified(&disk.id))
        }
        Change::GrowDisk { disk, size, owner } => {
            let size_gigabytes = gibibytes(provider, size)?.into();
            change_volume(api, volume_id(disk)?, VolumeChange::Resize { size_gigabytes }, &tag(owner)?).await.map(|action| changed(&disk.id, action))
        }
        Change::AttachDisk { disk, machine, slot: None, owner } =>
            change_volume(api, volume_id(disk)?, VolumeChange::Attach { droplet_id: machine_id(machine.id, machine.immutable_id)? }, &tag(owner)?).await.map(|action| changed(&disk.id, action)),
        Change::AttachDisk { .. } => Err(rejected("DigitalOcean assigns the block volume's device name")),
        Change::DetachDisk { disk, machine, owner, .. } =>
            change_volume(api, volume_id(disk)?, VolumeChange::Detach { droplet_id: machine_id(machine.id, machine.immutable_id)? }, &tag(owner)?).await.map(|action| changed(&disk.id, action)),
        Change::CaptureSnapshot { disk, owner } =>
            create_volume_snapshot(api, volume_id(disk)?, &owned_name(attempt), &tag(owner)?, &droplet_tag(attempt)).await.map(|snapshot| Receipt::identified(snapshot.id)),
        Change::ReserveAddress { family } => {
            let family = match family {
                zirbana_document::machine::assets::AddressFamily::Ipv4 => AddressFamily::Ipv4 { project: None },
                zirbana_document::machine::assets::AddressFamily::Ipv6 => AddressFamily::Ipv6,
            };
            reserve_address(api, region(spec)?, family).await.map(|(ip, action)| changed(&ip.to_string(), action))
        }
        Change::AssignAddress { address, machine, interface: None, configuration: None } => {
            let ip = address_id(address)?;
            let found = find_address(api, ip).await?.ok_or_else(|| rejected("the reserved IP is missing"))?;
            ensure_address_region(spec, &found)?;
            let droplet_id = machine_id(machine.id, machine.immutable_id)?;
            match found.assigned_to() {
                None => set_address_assignment(api, ip, ReservedAddressAssignment::Assign { droplet_id }).await.map(|action| changed(&address.id, Some(action))),
                Some(held) if held == droplet_id => Ok(Receipt::identified(&address.id)),
                Some(_) => Err(rejected("the reserved IP is already assigned to another Droplet")),
            }
        }
        Change::AssignAddress { .. } => Err(rejected("DigitalOcean assigns reserved IPs to a Droplet")),
        Change::UnassignAddress { address, machine, .. } => {
            let ip = address_id(address)?;
            let found = find_address(api, ip).await?.ok_or_else(|| rejected("the reserved IP is missing"))?;
            let expected = machine_id(machine.id, machine.immutable_id)?;
            match found.assigned_to() {
                None => Ok(Receipt::identified(&address.id)),
                Some(held) if held == expected => set_address_assignment(api, ip, ReservedAddressAssignment::Unassign).await.map(|action| changed(&address.id, Some(action))),
                Some(_) => Err(rejected("the reserved IP is no longer assigned to the recorded Droplet")),
            }
        }
        Change::CaptureImage { machine } => capture_image(api, machine_id(machine.id, machine.immutable_id)?, &owned_name(attempt), &tag(machine.allocation)?)
            .await
            .map(|receipt| Receipt { id: None, native: Some(lifecycle::Receipt::Digitalocean(receipt)) }),
    }
}

pub(in crate::compute) async fn retire(api: &Api, _spec: &Server, kind: Kind, identity: &Identity, owner: Uuid) -> Result<Receipt, VendorsError> {
    let id = identity.id.as_str();
    let ownership = droplet_tag(owner);
    let same = || (id == identity.immutable).then_some(()).ok_or_else(|| sdk(PROVIDER, "retire the asset")("the asset differs from its recorded identity"));
    match kind {
        Kind::Disk => {
            same()?;
            remove_volume(api, id.parse().map_err(sdk(PROVIDER, "decode the block volume ID"))?, &ownership).await?
        }
        Kind::Snapshot => {
            same()?;
            remove_snapshot(api, SnapshotId::Volume(id.parse().map_err(sdk(PROVIDER, "decode the volume snapshot ID"))?), owner).await?
        }
        Kind::Image => {
            same()?;
            remove_snapshot(api, SnapshotId::Droplet(id.parse().map_err(sdk(PROVIDER, "decode the Droplet image ID"))?), owner).await?
        }
        Kind::Address => return Err(sdk(PROVIDER, "release a reserved IP")("the provider does not expose an independent immutable address ownership marker")),
    }
    Ok(Receipt::identified(id))
}

fn ensure_address_region(spec: &Server, native: &Address) -> Result<(), VendorsError> {
    spec.region
        .as_deref()
        .is_none_or(|region| native.region() == Some(region))
        .then_some(())
        .ok_or_else(|| sdk(PROVIDER, "locate the reserved IP")("the observed address is in another region"))
}

fn owner_tag(tags: Option<&[String]>) -> Result<Option<Uuid>, ()> {
    match tags.into_iter().flatten().filter_map(|tag| tag.split_once(':').filter(|(label, _)| *label == ALLOCATION_LABEL).map(|(_, value)| value)).unique().at_most_one() {
        Ok(None) => Ok(None),
        Ok(Some(value)) => value.parse().map(Some).map_err(|_| ()),
        Err(_) => Err(()),
    }
}

fn snapshot_owner(snapshot: &Snapshot) -> Option<Uuid> {
    match owner_tag(snapshot.tags.as_deref()) {
        Ok(Some(owner)) => Some(owner),
        Ok(None) if snapshot.resource_type == SnapshotKind::Droplet => snapshot.name.strip_prefix("volume-")?.parse().ok(),
        Ok(None) | Err(()) => None,
    }
}

fn recorded_owner(tags: Option<&[String]>) -> Option<Uuid> { owner_tag(tags).ok().flatten() }

fn disk(held: Volume) -> Result<Resource, VendorsError> {
    let missing = sdk(Provider::Digitalocean, "observe the block volume");
    let id = held.id.to_string();
    let size = held.size_gigabytes.map(NonZero::get).ok_or_else(|| missing("the provider omitted the volume capacity"))?;
    let attach = held.droplet_ids.ok_or_else(|| missing("the provider omitted the Droplet attachments"))?;
    let attached = attach.into_iter().map(|machine| Attachment { machine: machine.to_string(), interface: None }).collect();
    let mut observed = resource(&id, &id, true, Details::Disk { bytes: Some(bytesize::ByteSize::gib(size).as_u64()), attached });
    observed.owner = recorded_owner(held.tags.as_deref());
    Ok(observed)
}

fn region(spec: &Server) -> Result<&str, VendorsError> {
    spec.region.as_deref().ok_or_else(|| sdk(Provider::Digitalocean, "locate the block storage resource")("the machine capacity has no selected region"))
}

fn owned_name(attempt: Uuid) -> String { format!("volume-{}", attempt.simple()) }
