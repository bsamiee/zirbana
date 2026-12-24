use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{
    self, AttributeValue, BlockDeviceMapping, DeviceType, EbsBlockDevice, EbsInstanceBlockDevice, EbsInstanceBlockDeviceSpecification, Filter, HttpTokensState,
    InstanceBlockDeviceMappingSpecification, InstanceIpv6Address, InstanceMetadataOptionsRequest, InstanceNetworkInterface, InstanceNetworkInterfaceSpecification, InstancePrivateIpAddress,
    InstanceStateName, InstanceTypeInfo, IpSource, Ipv6AddressAttribute, Placement, Reservation, ResourceType, Subnet, SubnetCidrBlockStateCode, SubnetIpv6CidrBlockAssociation, TagSpecification,
    VolumeType,
};
use base64::Engine;
use bytesize::ByteSize;
use futures::future::{OptionFuture, join};
use futures::{StreamExt, TryStreamExt, stream};
use ipnet::Ipv6Net;
use itertools::{Either, Itertools};
use uuid::Uuid;
use zirbana_accounts::aws::{Account, items, read_error, write_error};
use zirbana_accounts::ec2::{Kind, observation, owner_tags, tag};
use zirbana_accounts::{Discovery, Location, Observation, Owner, Provider, ProviderError, Refusal, Replay, Scope};

use super::{Change, DiskRetention, Machine, MachineDisk, NetworkInterface, Power, PowerState, Request, user_data};
use crate::disks::{DiskKind, check_exclusive, gibibytes};
use crate::hardware::{Hardware, architecture};
use crate::offers;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Aws;

const BATCH: usize = 1000;

pub(crate) const TOKEN: Replay = Replay::Token { valid: Duration::from_hours(24) };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Launch {
    pub image: String,
    pub subnet: Option<String>,
    pub security_groups: Vec<String>,
    pub ssh_key: Option<String>,
    pub public_ip: Option<bool>,
    pub user: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind for Machine {
    const FILTER: &'static str = "instance-id";
    const REPLAY: Replay = TOKEN;

    fn list(account: &Account, client: Client, filters: Option<Vec<Filter>>) -> Discovery<'_, Self> {
        let batches = items(client.describe_instances().set_filters(filters).into_paginator().items().send(), "list the EC2 instances").ready_chunks(BATCH);
        batches.then(move |reservations| describe(account, client.clone(), reservations)).flat_map(stream::iter).boxed()
    }

    async fn create(account: &Account, request: Request<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> {
        let client = Client::new(account.config());
        let launch = request.launch::<Launch>(PROVIDER)?;
        let subnet = request.joins(PROVIDER, launch.subnet.as_deref(), |network| &network.subnet)?;
        let subnet = subnet.ok_or_else(|| PROVIDER.refuse(request.name, "an instance needs a subnet or a prepared network"))?;
        let images = client.describe_images().image_ids(&launch.image).send().await.map_err(read_error("read the EC2 boot image"))?;
        let image = images.images().first().filter(|image| image.root_device_type() == Some(&DeviceType::Ebs));
        let root = image.and_then(|image| image.root_device_name()).ok_or_else(|| PROVIDER.refuse(&launch.image, "the image has no EBS root device"))?;
        let interface = InstanceNetworkInterfaceSpecification::builder()
            .device_index(0)
            .subnet_id(subnet)
            .set_associate_public_ip_address(launch.public_ip)
            .set_groups((!launch.security_groups.is_empty()).then(|| launch.security_groups.clone()))
            .delete_on_termination(true)
            .build();
        let ((kind, iops, throughput), (zone, zone_id)) = (performance(request.boot.kind), zone(account));
        let boot = EbsBlockDevice::builder()
            .encrypted(true)
            .set_volume_size(request.boot.bytes.map(|bytes| gibibytes(PROVIDER, bytes)).transpose()?)
            .volume_type(kind)
            .set_iops(iops)
            .set_throughput(throughput)
            .delete_on_termination(false)
            .build();
        let created = client
            .run_instances()
            .client_token(owner)
            .image_id(&launch.image)
            .instance_type(request.size.name(PROVIDER)?.into())
            .min_count(1)
            .max_count(1)
            .network_interfaces(interface)
            .placement(Placement::builder().set_availability_zone(zone).set_availability_zone_id(zone_id).build())
            .metadata_options(InstanceMetadataOptionsRequest::builder().http_tokens(HttpTokensState::Required).build())
            .tag_specifications(TagSpecification::builder().resource_type(ResourceType::Instance).tags(tag("Name", request.name)).tags(tag(Owner::KEY, owner)).build())
            .tag_specifications(owner_tags(ResourceType::Volume, owner))
            .tag_specifications(owner_tags(ResourceType::NetworkInterface, owner))
            .block_device_mappings(BlockDeviceMapping::builder().device_name(root).ebs(boot).build())
            .set_key_name(launch.ssh_key.clone())
            .user_data(base64::engine::general_purpose::STANDARD.encode(user_data(&launch.user, request.public_key)))
            .send()
            .await
            .map_err(write_error("launch the EC2 instance"))?;
        Ok(created.instances.into_iter().flatten().exactly_one().ok().and_then(|launched| launched.instance_id))
    }

    async fn apply(account: &Account, client: &Client, found: &Observation<Self>, change: &Change<'_>) -> Result<(), ProviderError> {
        let id = &found.identity.id;
        match change {
            Change::Power(Power::On) => client.start_instances().instance_ids(id).send().await.map(drop).map_err(write_error("start the EC2 instance")),
            Change::Power(stop) => client.stop_instances().instance_ids(id).force(*stop == Power::Cut).send().await.map(drop).map_err(write_error("stop the EC2 instance")),
            Change::Resize(size) => {
                let size = AttributeValue::builder().value(size.name(PROVIDER)?).build();
                client.modify_instance_attribute().instance_id(id).instance_type(size).send().await.map(drop).map_err(write_error("resize the EC2 instance"))
            }
            Change::Retain(disposition) => {
                check_exclusive(account, found, Some(*disposition)).await?;
                let changed = found.observed.disks.iter().map(|disk| (disk, disposition.for_disk(disk))).filter(|(disk, wanted)| disk.retention != *wanted).map(|(disk, wanted)| {
                    let kept = || PROVIDER.refuse(id, Refusal::Unsupported("the provider deletes its boot storage with it"));
                    let device = disk.interface.clone().filter(|_| disk.id.is_some()).ok_or_else(kept)?;
                    let ebs = EbsInstanceBlockDeviceSpecification::builder().delete_on_termination(wanted == DiskRetention::Delete).build();
                    Ok(InstanceBlockDeviceMappingSpecification::builder().device_name(device).ebs(ebs).build())
                });
                let changed = changed.collect::<Result<Vec<_>, ProviderError>>()?;
                let call = client.modify_instance_attribute().instance_id(id).set_block_device_mappings(Some(changed));
                call.send().await.map(drop).map_err(write_error("change the EBS volumes' termination policy"))
            }
        }
    }

    async fn delete(account: &Account, client: &Client, found: &Observation<Self>) -> Result<(), ProviderError> {
        check_exclusive(account, found, None).await?;
        client.terminate_instances().instance_ids(&found.identity.id).send().await.map(drop).map_err(write_error("terminate the EC2 instance"))
    }
}

pub(crate) fn zone(account: &Account) -> (Option<String>, Option<String>) {
    let region = account.config().region().map_or("", AsRef::as_ref);
    match account.location().zone.clone() {
        Some(name) if name.starts_with(region) => (Some(name), None),
        id => (None, id),
    }
}

pub(crate) fn performance(kind: Option<&DiskKind>) -> (VolumeType, Option<i32>, Option<i32>) {
    let count = |rate: Option<NonZero<u32>>| rate.and_then(|rate| rate.get().try_into().ok());
    (kind.map_or(VolumeType::Gp3, |kind| kind.name.as_str().into()), count(kind.and_then(|kind| kind.iops)), count(kind.and_then(|kind| kind.throughput)))
}

pub(crate) fn bytes(size: Option<i32>) -> Option<u64> { size?.try_into().ok().map(|size| ByteSize::gib(size).as_u64()) }

// --- [INSTANCES]

async fn describe(account: &Account, client: Client, reservations: Vec<Result<Reservation, ProviderError>>) -> Vec<Result<Observation<Machine>, ProviderError>> {
    let (reservations, unread): (Vec<_>, Vec<_>) = reservations.into_iter().partition_result();
    let live = reservations.iter().flat_map(Reservation::instances).filter(|native| !is_gone(native)).collect::<Vec<_>>();
    let names = live.iter().filter_map(|native| native.instance_type().cloned()).unique().collect::<Vec<_>>();
    let (types, public) = join(offers::aws::instance_types(&client, names), public_ranges(&client, &live)).await;
    let observed = public.map(|public| live.into_iter().map(|native| observe(account, native, &types, &public)).collect::<Vec<_>>());
    observed.unwrap_or_else(|error| vec![Err(error)]).into_iter().chain(unread.into_iter().map(Err)).collect()
}

fn is_gone(native: &types::Instance) -> bool {
    let ended_by_request = |code: &str| ["Client.UserInitiatedShutdown", "Client.InstanceInitiatedShutdown"].contains(&code);
    state(native) == Some(&InstanceStateName::Terminated) && native.state_reason().and_then(|reason| reason.code()).is_none_or(ended_by_request)
}

fn observe(account: &Account, native: &types::Instance, types: &Result<BTreeMap<String, InstanceTypeInfo>, ProviderError>, public: &[Ipv6Net]) -> Result<Observation<Machine>, ProviderError> {
    let missing = || ProviderError::incomplete(PROVIDER, native.instance_id().unwrap_or("an EC2 instance"));
    let state = state(native).ok_or_else(missing)?;
    let ephemeral = (native.root_device_type() != Some(&DeviceType::Ebs)).then(MachineDisk::ephemeral);
    let disks = native.block_device_mappings().iter().filter_map(|mapping| {
        let volume = mapping.ebs()?;
        Some(MachineDisk {
            id: EbsInstanceBlockDevice::volume_id(volume).map(str::to_owned),
            interface: mapping.device_name().map(str::to_owned),
            retention: if volume.delete_on_termination() == Some(true) { DiskRetention::Delete } else { DiskRetention::Retain },
            boot: mapping.device_name() == native.root_device_name(),
        })
    });
    let interfaces = native.network_interfaces().iter().filter_map(|interface| {
        let primary = interface.attachment().is_some_and(|attachment| attachment.device_index() == Some(0) && attachment.network_card_index().unwrap_or_default() == 0);
        Some(NetworkInterface { id: interface.network_interface_id()?.to_owned(), primary })
    });
    let power = match state {
        InstanceStateName::Pending => PowerState::Starting,
        InstanceStateName::Running => PowerState::Running,
        InstanceStateName::Stopping => PowerState::Stopping,
        InstanceStateName::Stopped => PowerState::Stopped,
        InstanceStateName::ShuttingDown => PowerState::Deleting,
        InstanceStateName::Terminated => PowerState::Deleted,
        _ => PowerState::Unknown,
    };
    let size = native.instance_type().ok_or_else(missing)?.as_str().to_owned();
    let specification = types.as_ref().map_or_else(Hardware::unknown, |types| types.get(&size).map_or_else(Hardware::default, offers::aws::hardware));
    let vcpus = native.cpu_options().and_then(|options| u32::try_from(options.core_count()?.checked_mul(options.threads_per_core()?)?).ok()).filter(|&cpus| cpus > 0);
    let architectures = native.architecture().map_or(specification.architectures, |arch| vec![architecture(arch.as_str())]);
    let (public, private) = addresses(native, public)?;
    let observed = Machine {
        state: state.as_str().to_owned(),
        power,
        size,
        hardware: Hardware { vcpus: vcpus.or(specification.vcpus), architectures, ..specification },
        disks: ephemeral.into_iter().chain(disks).collect(),
        interfaces: interfaces.collect(),
        public,
        private,
    };
    Ok(Observation {
        location: Location { region: None, zone: native.placement().and_then(|placement| account.zone([placement.availability_zone_id(), Placement::availability_zone(placement)])) },
        failure: (power == PowerState::Deleted).then(|| native.state_reason().and_then(|reason| reason.message()).unwrap_or("the instance ended while launching").to_owned()),
        ..observation(native.instance_id(), native.tags(), power.is_settled(), observed)?
    })
}

fn state(native: &types::Instance) -> Option<&InstanceStateName> { native.state()?.name() }

async fn public_ranges(client: &Client, natives: &[&types::Instance]) -> Result<Vec<Ipv6Net>, ProviderError> {
    let interfaces = natives.iter().flat_map(|native| native.network_interfaces()).filter(|interface| !interface.ipv6_addresses().is_empty());
    let ids = interfaces.filter_map(|interface| interface.subnet_id().map(str::to_owned)).unique().collect::<Vec<_>>();
    let subnets = (!ids.is_empty()).then(|| items(client.describe_subnets().set_subnet_ids(Some(ids)).into_paginator().items().send(), "read the EC2 IPv6 subnets").try_collect::<Vec<_>>());
    let subnets = OptionFuture::from(subnets).await.transpose()?;
    let is_public = |block: &&SubnetIpv6CidrBlockAssociation| match (block.ipv6_address_attribute(), block.ip_source()) {
        (Some(attribute), _) => *attribute == Ipv6AddressAttribute::Public,
        (None, source) => matches!(source, Some(IpSource::Amazon | IpSource::Byoip)),
    };
    let blocks = subnets.iter().flatten().flat_map(Subnet::ipv6_cidr_block_association_set);
    let associated = blocks.filter(|block| block.ipv6_cidr_block_state().and_then(|held| held.state()) == Some(&SubnetCidrBlockStateCode::Associated));
    Ok(associated.filter(is_public).filter_map(|block| block.ipv6_cidr_block()?.parse().ok()).collect())
}

fn addresses(native: &types::Instance, reachable: &[Ipv6Net]) -> Result<(Vec<IpAddr>, Vec<IpAddr>), ProviderError> {
    let interfaces = native.network_interfaces();
    let held = || interfaces.iter().flat_map(InstanceNetworkInterface::private_ip_addresses);
    let public = native.public_ip_address().into_iter().chain(held().filter_map(|ip| ip.association()?.public_ip()));
    let private = native.private_ip_address().into_iter().chain(held().filter_map(InstancePrivateIpAddress::private_ip_address));
    let ipv6 = interfaces.iter().flat_map(InstanceNetworkInterface::ipv6_addresses).filter_map(InstanceIpv6Address::ipv6_address);
    let is_reachable = |ip: &IpAddr| matches!(ip, IpAddr::V6(ip) if reachable.iter().any(|range| range.contains(ip)));
    let placed = public.map(|ip| (true, ip)).chain(private.chain(ipv6).map(|ip| (false, ip))).unique_by(|(_, ip)| *ip).map(|(public, ip)| ip.parse().map(|ip| (public || is_reachable(&ip), ip)));
    let placed = placed.collect::<Result<Vec<_>, _>>().map_err(ProviderError::sdk(PROVIDER, "decode an EC2 address"))?;
    Ok(placed.into_iter().partition_map(|(is_public, ip)| if is_public { Either::Left(ip) } else { Either::Right(ip) }))
}
