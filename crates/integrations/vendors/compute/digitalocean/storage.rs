use core::net::IpAddr;
use core::num::NonZero;

use itertools::Itertools;
use reqwest::StatusCode;
use rsdo::types::{
    DropletActionsPostBody, DropletActionsPostBodySubtype8, DropletActionsPostBodySubtype8Type, DropletsListSnapshotsResponseSnapshotsItemType, ReserveToRegion, ReservedIPsActionsPostBody,
    ReservedIPsActionsPostBodyVariant0Type, ReservedIPsActionsPostBodyVariant1Type, ReservedIPsCreateBody, ReservedIPv6ActionsPostBody, ReservedIPv6ActionsPostBodyVariant0Type,
    ReservedIPv6ActionsPostBodyVariant1Type, SnapshotsDeleteSnapshotId, SnapshotsGetResponseSnapshot, SnapshotsGetResponseSnapshotResourceType, SnapshotsGetSnapshotId,
    TagsAssignResourcesBodyResourcesItemResourceType, VolumeActionsPostByIdBody, VolumeActionsPostByIdBodySubtype0, VolumeActionsPostByIdBodySubtype0Type, VolumeActionsPostByIdBodySubtype1,
    VolumeActionsPostByIdBodySubtype1Type, VolumeActionsPostByIdBodySubtype2, VolumeActionsPostByIdBodySubtype2Type, VolumeSnapshotsCreateBody, VolumeSnapshotsCreateResponseSnapshot,
    VolumeSnapshotsListResponseSnapshotsItemResourceType, VolumesCreateBody, VolumesCreateResponse, VolumesGetResponseVolume, VolumesListRegion,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{ActionReceipt, assign_tag, execute, mutation, owns, positive, post, read, receipt, tagged};
use crate::account::Provider;
use crate::compute::AllocationError;
use crate::digitalocean::{account, catalog};
use crate::error::{VendorsError, sdk};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum VolumeChange {
    Attach(NonZero<u64>),
    Detach(NonZero<u64>),
    Resize { size_gib: NonZero<u64> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SnapshotId {
    Droplet(NonZero<u64>),
    Volume(Uuid),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AddressObservation {
    pub address: IpAddr,
    pub region: Option<String>,
    pub assigned_to: Option<NonZero<u64>>,
}

#[derive(Debug, Clone, Copy)]
pub enum AddressFamily {
    Ipv4 { project: Option<Uuid> },
    Ipv6,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReservedAddress {
    pub ip: IpAddr,
    pub action: Option<ActionReceipt>,
}

#[derive(Debug, Clone, Copy)]
pub enum ReservedAddressAssignment {
    Assign(NonZero<u64>),
    Unassign,
}

// --- [VOLUMES] -------------------------------------------------------------------------

pub async fn volume(id: Uuid, token: &str) -> Result<Option<VolumesGetResponseVolume>, VendorsError> { read_volume(&account(token)?, id).await }

async fn read_volume(http: &rsdo::Client, id: Uuid) -> Result<Option<VolumesGetResponseVolume>, VendorsError> {
    let failure = sdk(Provider::Digitalocean, "observe a block volume");
    match http.volumes_get(&id).await {
        Ok(answer) => {
            let volume = answer.into_inner().volume.ok_or_else(|| failure(format!("the response omitted volume {id}")))?;
            (volume.id.as_deref().and_then(|value| value.parse().ok()) == Some(id)).then_some(Some(volume)).ok_or_else(|| failure(format!("the response identified a different volume than {id}")))
        }
        Err(rsdo::Error::UnexpectedResponse(answer)) if answer.status() == StatusCode::NOT_FOUND => Ok(None),
        Err(error) => Err(sdk(Provider::Digitalocean, "read the block volume")(error)),
    }
}

pub async fn recover_volume(name: &str, region: VolumesListRegion, ownership: &str, token: &str) -> Result<Option<VolumesGetResponseVolume>, VendorsError> {
    let http = account(token)?;
    let operation = "recover a block volume";
    let volumes = catalog(async |page, per_page| {
        let answer = http.volumes_list(Some(name), Some(page), Some(per_page), Some(region)).await.map_err(sdk(Provider::Digitalocean, operation))?.into_inner();
        let next = answer.links.and_then(|links| links.pages?.subtype_0?.next);
        Ok((answer.volumes, next))
    })
    .await?;
    let id = volumes
        .into_iter()
        .filter(|volume| volume.name.as_deref() == Some(name) && volume.tags.as_deref().is_some_and(|tags| tags.iter().any(|tag| tag == ownership)))
        .map(|volume| volume.id)
        .unique()
        .at_most_one()
        .map_err(|_| sdk(Provider::Digitalocean, operation)(format!("tag {ownership} identifies multiple volumes named {name}")))?
        .map(|id| id.ok_or_else(|| sdk(Provider::Digitalocean, operation)(format!("volume {name} has no native ID")))?.parse().map_err(sdk(Provider::Digitalocean, operation)))
        .transpose()?;
    match id {
        None => Ok(None),
        Some(id) => read_volume(&http, id)
            .await?
            .map(|found| {
                let tags = found.tags.as_deref().unwrap_or_default();
                (found.name.as_deref() == Some(name) && tagged(tags, ownership, id)?)
                    .then_some(found)
                    .ok_or_else(|| sdk(Provider::Digitalocean, operation)(format!("{id} no longer matches {name} and {ownership}")))
            })
            .transpose(),
    }
}

pub async fn create_volume(input: &VolumesCreateBody, token: &str) -> Result<Uuid, AllocationError> {
    let http = account(token).map_err(AllocationError::Rejected)?;
    volume_receipt(mutation(http.volumes_create(input).await, "create a block volume").await?)
}

pub async fn restore_volume(name: &str, region: &str, source: Uuid, owner: &str, token: &str) -> Result<Uuid, AllocationError> {
    #[derive(Serialize)]
    struct Restore<'volume> {
        name: &'volume str,
        region: &'volume str,
        snapshot_id: Uuid,
        tags: [&'volume str; 1],
    }

    let response = post("volumes", &Restore { name, region, snapshot_id: source, tags: [owner] }, token).await?;
    volume_receipt(response)
}

fn volume_receipt(response: VolumesCreateResponse) -> Result<Uuid, AllocationError> {
    response
        .volume
        .and_then(|volume| volume.id?.parse().ok())
        .ok_or_else(|| AllocationError::Unconfirmed(sdk(Provider::Digitalocean, "read a volume receipt")("the response omitted a valid volume ID")))
}

pub async fn adopt_volume(id: Uuid, ownership: &str, token: &str) -> Result<(), AllocationError> {
    let http = account(token).map_err(AllocationError::Rejected)?;
    let held = read_volume(&http, id)
        .await
        .map_err(AllocationError::Rejected)?
        .ok_or_else(|| AllocationError::Rejected(sdk(Provider::Digitalocean, "adopt a block volume")(format!("volume {id} does not exist"))))?;
    match tagged(held.tags.as_deref().unwrap_or_default(), ownership, format_args!("volume {id}")).map_err(AllocationError::Rejected)? {
        true => Ok(()),
        false => assign_tag(&http, ownership, TagsAssignResourcesBodyResourcesItemResourceType::Volume, id.to_string()).await,
    }
}

pub async fn change_volume(id: Uuid, change: VolumeChange, ownership: &str, token: &str) -> Result<Option<ActionReceipt>, AllocationError> {
    let http = account(token).map_err(AllocationError::Rejected)?;
    let held = read_volume(&http, id)
        .await
        .map_err(AllocationError::Rejected)?
        .ok_or_else(|| AllocationError::Rejected(sdk(Provider::Digitalocean, "change a block volume")(format!("{id} does not exist"))))?;
    let operation = "change a block volume";
    ensure_volume_owner(&held, id, ownership).map_err(AllocationError::Rejected)?;
    let attached = |droplet| held.droplet_ids.as_deref().map(|ids| ids.iter().any(|&id| positive(id) == Some(droplet)));
    let satisfied = match change {
        VolumeChange::Attach(droplet) => attached(droplet) == Some(true),
        VolumeChange::Detach(droplet) => attached(droplet) == Some(false),
        VolumeChange::Resize { size_gib } => held.size_gigabytes.and_then(positive) == Some(size_gib),
    };
    match satisfied {
        true => Ok(None),
        false => {
            let request = match change {
                VolumeChange::Attach(droplet) | VolumeChange::Detach(droplet) => {
                    let droplet_id = i64::try_from(droplet.get()).map_err(sdk(Provider::Digitalocean, "encode a Droplet ID")).map_err(AllocationError::Rejected)?;
                    match change {
                        VolumeChange::Attach(_) => VolumeActionsPostByIdBody {
                            subtype_0: Some(VolumeActionsPostByIdBodySubtype0 { droplet_id, region: None, tags: None, type_: VolumeActionsPostByIdBodySubtype0Type::Attach }),
                            ..Default::default()
                        },
                        _ => VolumeActionsPostByIdBody {
                            subtype_1: Some(VolumeActionsPostByIdBodySubtype1 { droplet_id, region: None, type_: VolumeActionsPostByIdBodySubtype1Type::Detach }),
                            ..Default::default()
                        },
                    }
                }
                VolumeChange::Resize { size_gib } => {
                    let size_gigabytes = i64::try_from(size_gib.get()).map_err(sdk(Provider::Digitalocean, "encode the volume size")).map_err(AllocationError::Rejected)?;
                    VolumeActionsPostByIdBody {
                        subtype_2: Some(VolumeActionsPostByIdBodySubtype2 { region: None, size_gigabytes, type_: VolumeActionsPostByIdBodySubtype2Type::Resize }),
                        ..Default::default()
                    }
                }
            };
            let answer = mutation(http.volume_actions_post_by_id(&id, None, None, &request).await, operation).await?;
            receipt(answer.action.and_then(|effect| effect.id), operation).map(Some)
        }
    }
}

pub async fn remove_volume(id: Uuid, ownership: &str, token: &str) -> Result<(), AllocationError> {
    let http = account(token).map_err(AllocationError::Rejected)?;
    match read_volume(&http, id).await.map_err(AllocationError::Rejected)? {
        None => Ok(()),
        Some(held) => {
            ensure_volume_owner(&held, id, ownership).map_err(AllocationError::Rejected)?;
            mutation(http.volumes_delete(&id).await, "remove the block volume").await
        }
    }
}

pub async fn create_volume_snapshot(id: Uuid, name: &str, volume_owner: &str, snapshot_owner: &str, token: &str) -> Result<VolumeSnapshotsCreateResponseSnapshot, AllocationError> {
    let http = account(token).map_err(AllocationError::Rejected)?;
    let operation = "snapshot a block volume";
    let held = read_volume(&http, id).await.map_err(AllocationError::Rejected)?.ok_or_else(|| AllocationError::Rejected(sdk(Provider::Digitalocean, operation)(format!("{id} does not exist"))))?;
    ensure_volume_owner(&held, id, volume_owner).map_err(AllocationError::Rejected)?;
    let body = VolumeSnapshotsCreateBody { name: name.to_owned(), tags: Some(vec![snapshot_owner.to_owned()]) };
    mutation(http.volume_snapshots_create(&id, &body).await, operation)
        .await?
        .snapshot
        .filter(|snapshot| snapshot.resource_id.parse::<Uuid>().ok() == Some(id) && snapshot.name == name)
        .ok_or_else(|| AllocationError::Unconfirmed(sdk(Provider::Digitalocean, operation)(format!("the response omitted snapshot {name} for volume {id}"))))
}

pub async fn recover_volume_snapshot(source: Uuid, name: &str, snapshot_owner: &str, token: &str) -> Result<Option<Uuid>, VendorsError> {
    let http = account(token)?;
    let operation = "recover a block volume snapshot";
    let snapshots = catalog(async |page, per_page| {
        let page = http.volume_snapshots_list(&source, Some(page), Some(per_page)).await.map_err(sdk(Provider::Digitalocean, operation))?.into_inner();
        Ok((page.snapshots, page.links.and_then(|links| links.pages?.subtype_0?.next)))
    })
    .await?;
    snapshots
        .into_iter()
        .filter(|snapshot| {
            snapshot.resource_type == VolumeSnapshotsListResponseSnapshotsItemResourceType::Volume
                && snapshot.resource_id.parse::<Uuid>().ok() == Some(source)
                && snapshot.name == name
                && snapshot.tags.as_ref().is_some_and(|tags| tags.iter().any(|tag| tag == snapshot_owner))
        })
        .map(|snapshot| snapshot.id)
        .unique()
        .at_most_one()
        .map_err(|_| sdk(Provider::Digitalocean, operation)(format!("volume {source} has multiple snapshots named {name} tagged {snapshot_owner}")))?
        .map(|id| id.parse().map_err(sdk(Provider::Digitalocean, operation)))
        .transpose()
}

pub async fn capture_image(droplet: NonZero<u64>, name: &str, ownership: &str, token: &str) -> Result<ActionReceipt, AllocationError> {
    execute(
        droplet,
        &DropletActionsPostBody { subtype_8: Some(DropletActionsPostBodySubtype8 { name: Some(name.to_owned()), type_: DropletActionsPostBodySubtype8Type::Snapshot }), ..Default::default() },
        ownership,
        token,
    )
    .await
}

pub async fn recover_image(droplet: NonZero<u64>, name: &str, ownership: &str, token: &str) -> Result<Option<NonZero<u64>>, VendorsError> {
    let operation = "recover a Droplet snapshot";
    let http = account(token)?;
    let source = read(&http, droplet).await?.ok_or_else(|| sdk(Provider::Digitalocean, operation)(format!("Droplet {droplet} does not exist")))?;
    owns(&source, ownership)?;
    let snapshots = catalog(async |page, per_page| {
        let response = http.droplets_list_snapshots(droplet, Some(page), Some(per_page)).await.map_err(sdk(Provider::Digitalocean, operation))?.into_inner();
        let next = response.links.and_then(|links| links.pages?.subtype_0?.next);
        Ok((response.snapshots, next))
    })
    .await?;
    snapshots
        .into_iter()
        .filter(|snapshot| snapshot.type_ == DropletsListSnapshotsResponseSnapshotsItemType::Snapshot && snapshot.name == name)
        .map(|snapshot| snapshot.id)
        .unique()
        .at_most_one()
        .map_err(|_| sdk(Provider::Digitalocean, operation)(format!("Droplet {droplet} has multiple snapshots named {name}")))?
        .map(|id| positive(id).ok_or_else(|| sdk(Provider::Digitalocean, operation)(format!("snapshot {name} has an invalid image ID {id}"))))
        .transpose()
}

pub async fn snapshot(id: SnapshotId, token: &str) -> Result<Option<SnapshotsGetResponseSnapshot>, VendorsError> { read_snapshot(&account(token)?, id).await }

async fn read_snapshot(http: &rsdo::Client, id: SnapshotId) -> Result<Option<SnapshotsGetResponseSnapshot>, VendorsError> {
    let operation = "observe the snapshot";
    let identity: SnapshotsGetSnapshotId = id.native(SnapshotsGetSnapshotId::Variant0, SnapshotsGetSnapshotId::Variant1).map_err(sdk(Provider::Digitalocean, operation))?;
    let kind = match id {
        SnapshotId::Droplet(_) => SnapshotsGetResponseSnapshotResourceType::Droplet,
        SnapshotId::Volume(_) => SnapshotsGetResponseSnapshotResourceType::Volume,
    };
    match http.snapshots_get(&identity).await {
        Ok(answer) => answer
            .into_inner()
            .snapshot
            .filter(|snapshot| snapshot.id == identity.to_string() && snapshot.resource_type == kind)
            .map(Some)
            .ok_or_else(|| sdk(Provider::Digitalocean, operation)(format!("the response omitted snapshot {identity}"))),
        Err(rsdo::Error::UnexpectedResponse(answer)) if answer.status() == StatusCode::NOT_FOUND => Ok(None),
        Err(error) => Err(sdk(Provider::Digitalocean, operation)(error)),
    }
}

pub async fn adopt_snapshot(id: SnapshotId, ownership: &str, token: &str) -> Result<(), AllocationError> {
    let http = account(token).map_err(AllocationError::Rejected)?;
    let held = read_snapshot(&http, id)
        .await
        .map_err(AllocationError::Rejected)?
        .ok_or_else(|| AllocationError::Rejected(sdk(Provider::Digitalocean, "adopt the snapshot")("the requested snapshot does not exist")))?;
    match tagged(held.tags.as_deref().unwrap_or_default(), ownership, format_args!("snapshot {}", held.id)).map_err(AllocationError::Rejected)? {
        true => Ok(()),
        false => {
            let native = match id {
                SnapshotId::Droplet(_) => TagsAssignResourcesBodyResourcesItemResourceType::Image,
                SnapshotId::Volume(_) => TagsAssignResourcesBodyResourcesItemResourceType::VolumeSnapshot,
            };
            assign_tag(&http, ownership, native, held.id).await
        }
    }
}

pub async fn remove_snapshot(id: SnapshotId, ownership: &str, token: &str) -> Result<(), AllocationError> {
    let operation = "remove the snapshot";
    let http = account(token).map_err(AllocationError::Rejected)?;
    match read_snapshot(&http, id).await.map_err(AllocationError::Rejected)? {
        None => Ok(()),
        Some(held) => {
            tagged(held.tags.as_deref().unwrap_or_default(), ownership, format_args!("snapshot {}", held.id))
                .map_err(AllocationError::Rejected)?
                .then_some(())
                .ok_or_else(|| AllocationError::Rejected(sdk(Provider::Digitalocean, operation)(format!("snapshot {} does not carry tag {ownership}", held.id))))?;
            let identity: SnapshotsDeleteSnapshotId =
                id.native(SnapshotsDeleteSnapshotId::Variant0, SnapshotsDeleteSnapshotId::Variant1).map_err(sdk(Provider::Digitalocean, operation)).map_err(AllocationError::Rejected)?;
            mutation(http.snapshots_delete(&identity).await, operation).await
        }
    }
}

impl SnapshotId {
    fn native<T>(self, droplet: impl FnOnce(i64) -> T, volume: impl FnOnce(String) -> T) -> Result<T, core::num::TryFromIntError> {
        match self {
            Self::Droplet(id) => i64::try_from(id.get()).map(droplet),
            Self::Volume(id) => Ok(volume(id.to_string())),
        }
    }
}

fn ensure_volume_owner(held: &VolumesGetResponseVolume, id: Uuid, ownership: &str) -> Result<(), VendorsError> {
    tagged(held.tags.as_deref().unwrap_or_default(), ownership, format_args!("volume {id}"))?
        .then_some(())
        .ok_or_else(|| sdk(Provider::Digitalocean, "match a volume owner")(format!("volume {id} does not carry tag {ownership}")))
}

// --- [ADDRESSES] -----------------------------------------------------------------------

pub async fn reserve_address(region: &str, family: AddressFamily, token: &str) -> Result<ReservedAddress, AllocationError> {
    let operation = "reserve an address";
    let http = account(token).map_err(AllocationError::Rejected)?;
    let reserved = match family {
        AddressFamily::Ipv4 { project } => {
            let response = mutation(http.reserved_i_ps_create(&ReservedIPsCreateBody::ReserveToRegion { project_id: project, region: region.to_owned() }).await, operation).await?;
            (
                response.reserved_ip.and_then(|reservation| reservation.ip).map(IpAddr::V4),
                response.links.into_iter().flat_map(|links| links.actions).find_map(|link| link.id.and_then(positive)).map(|id| ActionReceipt { id }),
            )
        }
        AddressFamily::Ipv6 => {
            let response = mutation(http.reserved_i_pv6_create(&ReserveToRegion { region_slug: region.to_owned() }).await, operation).await?;
            (response.reserved_ipv6.and_then(|reservation| reservation.ip).map(IpAddr::V6), None)
        }
    };
    let (ip, action) = reserved;
    ip.map(|ip| ReservedAddress { ip, action }).ok_or_else(|| AllocationError::Unconfirmed(sdk(Provider::Digitalocean, operation)("the response omitted the allocated address")))
}

pub async fn address(address: IpAddr, token: &str) -> Result<Option<AddressObservation>, VendorsError> {
    let operation = "observe the reserved address";
    let http = account(token)?;
    let absent = || sdk(Provider::Digitalocean, operation)(format!("the response did not identify {address}"));
    let (region, assigned_to) = match address {
        IpAddr::V4(ip) => match http.reserved_i_ps_get(&ip).await {
            Ok(answer) => {
                let held = answer.into_inner().reserved_ip.filter(|held| held.ip == Some(ip)).ok_or_else(absent)?;
                (held.region.map(|region| region.slug), held.droplet.and_then(|droplet| positive(droplet.subtype_1?.id)))
            }
            Err(rsdo::Error::UnexpectedResponse(answer)) if answer.status() == StatusCode::NOT_FOUND => return Ok(None),
            Err(error) => return Err(sdk(Provider::Digitalocean, operation)(error)),
        },
        IpAddr::V6(ip) => match http.reserved_i_pv6_get(&ip).await {
            Ok(answer) => {
                let held = answer.into_inner().reserved_ipv6.filter(|held| held.ip == Some(ip)).ok_or_else(absent)?;
                (held.region_slug, held.droplet.and_then(|droplet| positive(droplet.subtype_1?.id)))
            }
            Err(rsdo::Error::UnexpectedResponse(answer)) if answer.status() == StatusCode::NOT_FOUND => return Ok(None),
            Err(error) => return Err(sdk(Provider::Digitalocean, operation)(error)),
        },
    };
    Ok(Some(AddressObservation { address, region, assigned_to }))
}

pub async fn set_address_assignment(address: IpAddr, assignment: ReservedAddressAssignment, token: &str) -> Result<ActionReceipt, AllocationError> {
    let operation = "update the reserved address assignment";
    let http = account(token).map_err(AllocationError::Rejected)?;
    let numeric = |droplet: NonZero<u64>| i64::try_from(droplet.get()).map_err(sdk(Provider::Digitalocean, "encode a Droplet ID")).map_err(AllocationError::Rejected);
    let id = match address {
        IpAddr::V4(ip) => {
            let body = match assignment {
                ReservedAddressAssignment::Assign(droplet) => ReservedIPsActionsPostBody::Variant1 { droplet_id: numeric(droplet)?, type_: ReservedIPsActionsPostBodyVariant1Type::Assign },
                ReservedAddressAssignment::Unassign => ReservedIPsActionsPostBody::Variant0 { type_: ReservedIPsActionsPostBodyVariant0Type::Unassign },
            };
            mutation(http.reserved_i_ps_actions_post(&ip, &body).await, operation).await?.action.and_then(|action| action.id)
        }
        IpAddr::V6(ip) => {
            let body = match assignment {
                ReservedAddressAssignment::Assign(droplet) => ReservedIPv6ActionsPostBody::Variant1 { droplet_id: numeric(droplet)?, type_: ReservedIPv6ActionsPostBodyVariant1Type::Assign },
                ReservedAddressAssignment::Unassign => ReservedIPv6ActionsPostBody::Variant0 { type_: ReservedIPv6ActionsPostBodyVariant0Type::Unassign },
            };
            mutation(http.reserved_i_pv6_actions_post(&ip, &body).await, operation).await?.action.and_then(|action| action.id)
        }
    };
    receipt(id, operation)
}

pub async fn release_address(address: IpAddr, token: &str) -> Result<(), AllocationError> {
    let http = account(token).map_err(AllocationError::Rejected)?;
    let response = match address {
        IpAddr::V4(ip) => http.reserved_i_ps_delete(&ip).await,
        IpAddr::V6(ip) => http.reserved_i_pv6_delete(&ip).await,
    };
    mutation(response, "release the reserved address").await
}
