use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::time::Duration;
use std::collections::BTreeMap;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::config::Builder;
use aws_sdk_ec2::config::retry::RetryConfig;
use aws_sdk_ec2::types::{
    self, AttributeValue, BlockDeviceMapping, DeviceType, EbsBlockDevice, EbsInstanceBlockDevice, EbsInstanceBlockDeviceSpecification, Filter, HttpTokensState,
    InstanceBlockDeviceMappingSpecification, InstanceIpv6Address, InstanceMetadataOptionsRequest, InstanceNetworkInterface, InstanceNetworkInterfaceAssociation, InstanceNetworkInterfaceSpecification,
    InstancePrivateIpAddress, InstanceStateName, InstanceTypeInfo, IpSource, Ipv6AddressAttribute, Placement, Reservation, ResourceType, Subnet, SubnetCidrBlockStateCode,
    SubnetIpv6CidrBlockAssociation, Tag, TagSpecification, VolumeType,
};
use aws_smithy_types_convert::stream::PaginationStreamExt;
use base64::Engine;
use futures::future::{OptionFuture, join};
use futures::{TryStreamExt, stream};
use ipnet::Ipv6Net;
use itertools::{Either, Itertools};
use uuid::Uuid;
use zirbana_accounts::aws::{Account, read_error, write_error};
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Replay, Scope, Submission, Supplier};

use super::{Change, DiskRetention, Machine, MachineDisk, NetworkInterface, Power, PowerState, Request, user_data};
use crate::disks::{check_exclusive, gibibytes};
use crate::hardware::{Hardware, architecture};
use crate::offers;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Aws;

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

struct Launched {
    types: Result<BTreeMap<String, InstanceTypeInfo>, ProviderError>,
    ranges: Vec<(Ipv6Net, bool)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Machine> for Account {
    fn list(&self) -> Discovery<'_, Machine> { instances(self, None) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Machine>>, ProviderError> { lookup.select(PROVIDER, instances(self, Some(selection("instance-id", lookup)))).await }

    fn replay(&self) -> Replay { TOKEN }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let client = Client::new(self.config());
        let launch = request.launch::<Launch>(PROVIDER)?;
        let subnet = subnet(self, &client, launch, &request).await?;
        let images = client.describe_images().image_ids(&launch.image).send().await.map_err(read_error("read the EC2 boot image"))?;
        let root = images.images().iter().find(|image| image.root_device_type() == Some(&DeviceType::Ebs)).and_then(|image| image.root_device_name());
        let root = root.ok_or_else(|| PROVIDER.refuse(&launch.image, "the image has no EBS root device"))?;
        let interface = InstanceNetworkInterfaceSpecification::builder()
            .device_index(0)
            .subnet_id(subnet)
            .set_associate_public_ip_address(launch.public_ip)
            .set_groups((!launch.security_groups.is_empty()).then(|| launch.security_groups.clone()))
            .delete_on_termination(true)
            .build();
        let kind = request.boot.kind;
        let boot = EbsBlockDevice::builder()
            .encrypted(true)
            .set_volume_size(request.boot.bytes.map(|bytes| gibibytes(PROVIDER, bytes)).transpose()?)
            .volume_type(kind.map_or(VolumeType::Gp3, |kind| kind.name.as_str().into()))
            .set_iops(kind.and_then(|kind| kind.iops?.get().try_into().ok()))
            .set_throughput(kind.and_then(|kind| kind.throughput?.get().try_into().ok()))
            .delete_on_termination(false)
            .build();
        let created = client
            .run_instances()
            .client_token(owner.to_string())
            .image_id(&launch.image)
            .instance_type(request.size.name(PROVIDER)?.into())
            .min_count(1)
            .max_count(1)
            .network_interfaces(interface)
            .metadata_options(InstanceMetadataOptionsRequest::builder().http_tokens(HttpTokensState::Required).build())
            .tag_specifications(TagSpecification::builder().resource_type(ResourceType::Instance).tags(tag("Name", request.name)).tags(tag(Owner::KEY, &owner.to_string())).build())
            .tag_specifications(owner_tags(ResourceType::Volume, owner))
            .tag_specifications(owner_tags(ResourceType::NetworkInterface, owner))
            .block_device_mappings(BlockDeviceMapping::builder().device_name(root).ebs(boot).build())
            .set_key_name(launch.ssh_key.clone())
            .user_data(base64::engine::general_purpose::STANDARD.encode(user_data(&launch.user, request.public_key)))
            .send()
            .await
            .map_err(write_error("launch the EC2 instance"))?;
        let id = created.instances().iter().exactly_one().ok().and_then(types::Instance::instance_id);
        id.map(|id| Submission::new(id, None)).ok_or_else(|| ProviderError::incomplete(PROVIDER, request.name).unconfirmed())
    }

    async fn mark(&self, found: &Observation<Machine>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { mark(self, found, owner).await }

    async fn apply(&self, found: &Observation<Machine>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (client, id) = (Client::new(&self.at(&found.location)), &found.identity.id);
        match change {
            Change::Power(Power::On) => client.start_instances().instance_ids(id).send().await.map(drop).map_err(write_error("start the EC2 instance")),
            Change::Power(stop) => client.stop_instances().instance_ids(id).force(*stop == Power::Cut).send().await.map(drop).map_err(write_error("stop the EC2 instance")),
            Change::Resize(size) => {
                let size = AttributeValue::builder().value(size.name(PROVIDER)?).build();
                client.modify_instance_attribute().instance_id(id).instance_type(size).send().await.map(drop).map_err(write_error("resize the EC2 instance"))
            }
            Change::Retain(disposition) => {
                check_exclusive(self, found, Some(*disposition)).await?;
                let changed = found.observed.disks.iter().map(|disk| (disk, disposition.for_disk(disk))).filter(|(disk, wanted)| disk.retention != *wanted).map(|(disk, wanted)| {
                    let kept = || PROVIDER.refuse(id, Refusal::Unsupported("the provider deletes its boot storage with it"));
                    let device = disk.interface.clone().filter(|_| disk.id.is_some()).ok_or_else(kept)?;
                    let ebs = EbsInstanceBlockDeviceSpecification::builder().delete_on_termination(wanted == DiskRetention::Delete).build();
                    Ok(InstanceBlockDeviceMappingSpecification::builder().device_name(device).ebs(ebs).build())
                });
                let changed = changed.collect::<Result<Vec<_>, ProviderError>>()?;
                let request = client.modify_instance_attribute().instance_id(id).set_block_device_mappings(Some(changed));
                request.send().await.map(drop).map_err(write_error("change the EBS volumes' termination policy"))
            }
        }
        .map(|()| None)
    }

    async fn delete(&self, found: &Observation<Machine>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        check_exclusive(self, found, None).await?;
        let request = Client::new(&self.at(&found.location)).terminate_instances().instance_ids(&found.identity.id);
        request.send().await.map(|_| None).map_err(write_error("terminate the EC2 instance"))
    }
}

async fn subnet<'input>(account: &Account, client: &Client, launch: &'input Launch, request: &Request<'input>) -> Result<&'input str, ProviderError> {
    let id = request.joins(PROVIDER, launch.subnet.as_deref(), |network| &network.subnet)?.ok_or_else(|| PROVIDER.refuse(request.name, "an instance needs a subnet or a prepared network"))?;
    let found = client.describe_subnets().subnet_ids(id).send().await.map_err(read_error("read the EC2 launch subnet"))?;
    let zone = &account.location().zone;
    let is_usable = found.subnets().first().is_some_and(|subnet| {
        request.network.is_none_or(|network| subnet.vpc_id() == Some(&network.network)) && (zone.is_none() || [subnet.availability_zone_id(), subnet.availability_zone()].contains(&zone.as_deref()))
    });
    is_usable.then_some(id).ok_or_else(|| PROVIDER.refuse(id, "the subnet is in another network or Availability Zone"))
}

// --- [INSTANCES]

fn instances(account: &Account, filter: Option<Filter>) -> Discovery<'_, Machine> {
    account.discover(move |config| {
        let client = Client::new(&config);
        let pages = client.describe_instances().set_filters(filter.clone().map(|filter| vec![filter])).into_paginator().send().into_stream_03x().map_err(read_error("list the EC2 instances"));
        pages.and_then(move |page| describe(account, client.clone(), page.reservations.unwrap_or_default())).map_ok(stream::iter).try_flatten()
    })
}

async fn describe(account: &Account, client: Client, reservations: Vec<Reservation>) -> Result<Vec<Result<Observation<Machine>, ProviderError>>, ProviderError> {
    let live = reservations.iter().flat_map(Reservation::instances).filter(|native| !is_gone(native)).collect::<Vec<_>>();
    let names = live.iter().filter_map(|native| native.instance_type().cloned()).unique().collect::<Vec<_>>();
    let (types, ranges) = join(offers::aws::instance_types(&client, names), ipv6_ranges(&client, &live)).await;
    let launched = Launched { types, ranges: ranges? };
    Ok(live.into_iter().map(|native| observe(account, native, &launched)).collect())
}

fn is_gone(native: &types::Instance) -> bool {
    let ended_by_request = |code: &str| ["Client.UserInitiatedShutdown", "Client.InstanceInitiatedShutdown"].contains(&code);
    state(native) == Some(&InstanceStateName::Terminated) && native.state_reason().and_then(|reason| reason.code()).is_none_or(ended_by_request)
}

fn observe(account: &Account, native: &types::Instance, launched: &Launched) -> Result<Observation<Machine>, ProviderError> {
    let missing = || ProviderError::incomplete(PROVIDER, native.instance_id().unwrap_or("an EC2 instance"));
    let id = native.instance_id().ok_or_else(missing)?;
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
    let specification = launched.types.as_ref().map_or_else(Hardware::unknown, |types| types.get(&size).map_or_else(Hardware::default, offers::aws::hardware));
    let vcpus = native.cpu_options().and_then(|options| u32::try_from(options.core_count()?.checked_mul(options.threads_per_core()?)?).ok()).filter(|&cpus| cpus > 0);
    let architectures = native.architecture().map_or(specification.architectures, |arch| vec![architecture(arch.as_str())]);
    let (public, private) = addresses(native, &launched.ranges)?;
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
        name: named(native.tags()),
        location: Location { region: None, zone: native.placement().and_then(|placement| account.zone([placement.availability_zone_id(), Placement::availability_zone(placement)])) },
        failure: (power == PowerState::Deleted).then(|| native.state_reason().and_then(|reason| reason.message()).unwrap_or("the instance ended while launching").to_owned()),
        ..Observation::new(id, id, marked(native.tags()), power.is_settled(), observed)
    })
}

fn state(native: &types::Instance) -> Option<&InstanceStateName> { native.state()?.name() }

async fn ipv6_ranges(client: &Client, natives: &[&types::Instance]) -> Result<Vec<(Ipv6Net, bool)>, ProviderError> {
    let interfaces = natives.iter().flat_map(|native| native.network_interfaces()).filter(|interface| !interface.ipv6_addresses().is_empty());
    let ids = interfaces.filter_map(|interface| interface.subnet_id().map(str::to_owned)).unique().collect::<Vec<_>>();
    let subnets = OptionFuture::from((!ids.is_empty()).then(|| client.describe_subnets().set_subnet_ids(Some(ids)).into_paginator().items().send().try_collect()));
    let subnets = subnets.await.transpose().map_err(read_error("read the EC2 IPv6 subnets"))?.unwrap_or_default();
    let is_public = |block: &SubnetIpv6CidrBlockAssociation| match (block.ipv6_address_attribute(), block.ip_source()) {
        (Some(attribute), _) => *attribute == Ipv6AddressAttribute::Public,
        (None, source) => matches!(source, Some(IpSource::Amazon | IpSource::Byoip)),
    };
    let blocks = subnets.iter().flat_map(Subnet::ipv6_cidr_block_association_set);
    let associated = blocks.filter(|block| block.ipv6_cidr_block_state().and_then(|held| held.state()) == Some(&SubnetCidrBlockStateCode::Associated));
    Ok(associated.filter_map(|block| Some((block.ipv6_cidr_block()?.parse().ok()?, is_public(block)))).collect())
}

fn addresses(native: &types::Instance, ranges: &[(Ipv6Net, bool)]) -> Result<(Vec<IpAddr>, Vec<IpAddr>), ProviderError> {
    let interfaces = native.network_interfaces();
    let secondary = || interfaces.iter().flat_map(InstanceNetworkInterface::private_ip_addresses);
    let associations = interfaces.iter().filter_map(InstanceNetworkInterface::association).chain(secondary().filter_map(InstancePrivateIpAddress::association));
    let public = native.public_ip_address().into_iter().chain(associations.filter_map(InstanceNetworkInterfaceAssociation::public_ip)).map(Either::Left);
    let private = interfaces.iter().filter_map(InstanceNetworkInterface::private_ip_address).chain(secondary().filter_map(InstancePrivateIpAddress::private_ip_address)).map(Either::Right);
    let ipv4 = public.chain(native.private_ip_address().map(Either::Right)).chain(private).map(|ip| ip.map_either(str::parse::<Ipv4Addr>, str::parse::<Ipv4Addr>).factor_err());
    let ipv4 = ipv4.map_ok(|ip| ip.map_either(IpAddr::V4, IpAddr::V4));
    let ipv6 = interfaces.iter().flat_map(InstanceNetworkInterface::ipv6_addresses).filter_map(InstanceIpv6Address::ipv6_address).map(|ip| {
        let ip = ip.parse::<Ipv6Addr>()?;
        let is_reachable = ranges.iter().any(|(range, reachable)| *reachable && range.contains(&ip));
        Ok(if is_reachable { Either::Left(IpAddr::V6(ip)) } else { Either::Right(IpAddr::V6(ip)) })
    });
    let held = ipv4.chain(ipv6).collect::<Result<Vec<_>, core::net::AddrParseError>>().map_err(ProviderError::sdk(PROVIDER, "decode an EC2 address"))?;
    Ok(held.into_iter().unique().partition_map(core::convert::identity))
}

// --- [MARKS]

pub(crate) async fn mark<T: Sync>(account: &Account, found: &Observation<T>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
    let request = Client::new(&account.at(&found.location)).create_tags().resources(&found.identity.id).tags(tag(Owner::KEY, &owner.to_string()));
    request.send().await.map(|_| None).map_err(write_error("tag the EC2 resource with its owner"))
}

fn tag(key: &str, value: &str) -> Tag { Tag::builder().key(key).value(value).build() }

pub(crate) fn owner_tags(resource: ResourceType, owner: Uuid) -> TagSpecification { TagSpecification::builder().resource_type(resource).tags(tag(Owner::KEY, &owner.to_string())).build() }

pub(crate) fn marked(tags: &[Tag]) -> Option<Owner> { Owner::among(tags.iter().filter_map(|tag| tag.key().zip(tag.value()))) }

pub(crate) fn named(tags: &[Tag]) -> Option<String> { tags.iter().find(|tag| tag.key() == Some("Name"))?.value().filter(|name| !name.is_empty()).map(str::to_owned) }

// --- [REQUESTS]

pub(crate) fn selection(id_filter: &str, lookup: Lookup<'_>) -> Filter {
    let (name, value) = match lookup {
        Lookup::Id(id) => (id_filter.to_owned(), id.to_owned()),
        Lookup::Owner(owner) => (format!("tag:{}", Owner::KEY), owner.to_string()),
    };
    Filter::builder().name(name).values(value).build()
}

pub(crate) fn once() -> Builder { Builder::new().retry_config(RetryConfig::disabled()) }
