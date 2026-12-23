use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::collections::BTreeMap;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::config::Builder;
use aws_sdk_ec2::config::retry::RetryConfig;
use aws_sdk_ec2::types::{
    self, AttributeValue, BlockDeviceMapping, DeviceType, EbsBlockDevice, EbsInstanceBlockDevice, EbsInstanceBlockDeviceSpecification, Filter, HttpTokensState,
    InstanceBlockDeviceMappingSpecification, InstanceIpv6Address, InstanceMetadataOptionsRequest, InstanceNetworkInterface, InstanceNetworkInterfaceAssociation, InstanceNetworkInterfaceSpecification,
    InstancePrivateIpAddress, InstanceStateName, InstanceType, IpSource, Ipv6AddressAttribute, Placement, Reservation, ResourceType, Subnet, SubnetCidrBlockStateCode, SubnetIpv6CidrBlockAssociation,
    Tag, TagSpecification, VolumeType,
};
use aws_types::SdkConfig;
use base64::Engine;
use futures::future::{self, OptionFuture};
use ipnet::Ipv6Net;
use itertools::{Either, Itertools};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::aws::{account_id, read_error, write_error};
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use super::{CreateRequest, DiskDisposition, DiskRetention, Instance, Machine, MachineDisk, MachineProvider, NetworkInterface, PowerState, Receipt};
use crate::cloud_init::user_data;
use crate::disks::Disk;
use crate::hardware::{Hardware, architecture};
use crate::offers::{self, Offer};
use crate::resource::{Lookup, Observation, Scope};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Aws;

pub(crate) const OWNER_TAG: &str = "owner";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REGIONS]

#[derive(Debug, Clone)]
pub struct Region {
    pub(crate) client: Client,
    pub(crate) zone: Option<String>,
    pub(crate) config: SdkConfig,
}

impl Region {
    #[must_use]
    pub fn new(config: SdkConfig, zone: Option<String>) -> Self { Self { client: Client::new(&config), zone, config } }

    pub(crate) fn name(&self) -> &str { self.config.region().map_or("", AsRef::as_ref) }

    async fn native(&self, lookup: Lookup<'_>) -> Result<Option<types::Instance>, ProviderError> {
        let reservations = self.client.describe_instances().filters(selection("instance-id", lookup)).into_paginator().items().send().try_collect().await;
        let reservations = reservations.map_err(read_error("describe the EC2 instance"))?;
        let live = reservations.iter().flat_map(Reservation::instances).filter(|instance| state(instance) != Some(&InstanceStateName::Terminated));
        let Some(found) = unique(live, lookup)?.cloned() else { return Ok(None) };
        let zones = [found.placement().and_then(Placement::availability_zone_id), found.placement().and_then(Placement::availability_zone)];
        let is_within = self.zone.is_none() || zones.contains(&self.zone.as_deref());
        is_within.then_some(Some(found)).ok_or_else(|| refused(lookup, "the instance is in another Availability Zone"))
    }
}

#[async_trait(?Send)]
impl Scope for Region {
    fn provider(&self) -> Provider { PROVIDER }

    async fn instance(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Instance>>, ProviderError> { self.native(lookup).await?.as_ref().map(describe).transpose() }

    async fn disk(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Disk>>, ProviderError> { self.read_disk(lookup).await }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let Change { id, effect } = operation.receipt(PROVIDER)?;
        let lookup = Lookup::Id(&id);
        match id.split_once('-').map(|(kind, _)| kind) {
            Some("vol") => self.has_changed_disk(&id, &effect).await,
            Some("snap") => self.read_snapshot(None, lookup, true).await.map(|found| effect.is_reached(found.as_ref())),
            Some("ami") => self.read_image(lookup, true).await.map(|found| effect.is_reached(found.as_ref())),
            Some("eipalloc") => self.read_address(lookup).await.map(|found| match (&effect, &found) {
                (Effect::Assign(interface), Some(found)) => found.observed.assigned.iter().any(|held| held.interface.as_ref() == Some(interface)),
                (Effect::Unassign, Some(found)) => found.observed.assigned.is_empty(),
                _ => effect.is_reached(found.as_ref()),
            }),
            _ => self.instance(lookup).await.map(|found| match (&effect, &found) {
                (Effect::Power(running), Some(found)) => found.observed.power == if *running { PowerState::Running } else { PowerState::Stopped },
                (Effect::Resize(size), Some(found)) => found.observed.size == *size,
                (Effect::DiskRetention(retention), Some(found)) => retention.is_settled(&found.observed.disks),
                _ => effect.is_reached(found.as_ref()),
            }),
        }
        .map(Progress::from)
    }
}

#[derive(Serialize, Deserialize)]
struct Change {
    id: String,
    effect: Effect,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Effect {
    Create,
    Adopt(Uuid),
    Power(bool),
    Resize(String),
    DiskRetention(DiskDisposition),
    Grow(i32),
    Attach(String),
    Detach(String),
    Assign(String),
    Unassign,
    Delete,
}

impl Effect {
    pub(crate) fn on(self, id: &str) -> Operation { Operation::new(PROVIDER, json!(Change { id: id.to_owned(), effect: self })) }

    pub(crate) fn is_reached<T>(&self, found: Option<&Observation<T>>) -> bool {
        match (self, found) {
            (Self::Delete, found) => found.is_none(),
            (Self::Adopt(owner), Some(found)) => found.owner == Some(*owner),
            (Self::Create, Some(found)) => found.ready,
            _ => false,
        }
    }
}

// --- [MACHINES]

#[derive(Debug, Clone)]
pub struct Machines {
    pub region: Region,
    pub instance_type: String,
    pub launch: Option<Launch>,
}

#[derive(Debug, Clone)]
pub struct Launch {
    pub image: String,
    pub subnet: Option<String>,
    pub security_groups: Vec<String>,
    pub ssh_key: Option<String>,
    pub public_ip: Option<bool>,
    pub user: String,
}

#[async_trait(?Send)]
impl MachineProvider for Machines {
    fn create_is_idempotent(&self) -> bool { true }

    async fn creation_account(&self) -> Result<Option<String>, ProviderError> { account_id(&self.region.config).await.map(Some) }

    fn scope(&self) -> &dyn Scope { &self.region }

    fn matches_size(&self, size: &str, _: &Hardware) -> bool { self.instance_type == size }

    async fn read(&self, id: &str) -> Result<Option<Machine>, ProviderError> {
        let Some(native) = self.region.native(Lookup::Id(id)).await? else { return Ok(None) };
        let Observation { identity, observed: Instance { size, power, .. }, .. } = describe(&native)?;
        let (specification, addresses) = future::join(offers::aws::instance_type(&self.region.client, &InstanceType::from(size.as_str()), self.region.name()), self.region.addresses(&native)).await;
        let (public, private) = addresses?;
        let hardware = specification.as_ref().map_or_else(Hardware::unknown, offers::aws::hardware);
        let vcpus = native.cpu_options().and_then(|options| u32::try_from(options.core_count()?.checked_mul(options.threads_per_core()?)?).ok()).filter(|&cpus| cpus > 0);
        Ok(Some(Machine {
            id: identity.immutable,
            state: state(&native).map_or_default(|state| state.as_str().to_owned()),
            power,
            region: self.region.name().to_owned(),
            zone: native.placement().and_then(|placement| placement.availability_zone_id().or_else(|| placement.availability_zone())).map(str::to_owned),
            size,
            hardware: Hardware { vcpus: vcpus.or(hardware.vcpus), architectures: native.architecture().map_or(hardware.architectures, |arch| vec![architecture(arch.as_str())]), ..hardware },
            public,
            private,
        }))
    }

    async fn offer(&self, at: Timestamp) -> Result<Offer, ProviderError> { offers::aws::read(self, at).await }

    async fn create(&self, request: &CreateRequest<'_>) -> Result<Receipt, ProviderError> {
        let client = &self.region.client;
        let launch = self.launch.as_ref().ok_or_else(|| refused(request.name, "creating an instance needs its launch settings"))?;
        let subnet = self.subnet(launch, request).await?;
        let images = client.describe_images().image_ids(&launch.image).send().await.map_err(read_error("read the EC2 boot image"))?;
        let root = images.images().iter().find(|image| image.root_device_type() == Some(&DeviceType::Ebs)).and_then(|image| image.root_device_name());
        let root = root.ok_or_else(|| refused(&launch.image, "the image has no EBS root device"))?;
        let interface = InstanceNetworkInterfaceSpecification::builder()
            .device_index(0)
            .subnet_id(subnet)
            .set_associate_public_ip_address(launch.public_ip)
            .set_groups((!launch.security_groups.is_empty()).then(|| launch.security_groups.clone()))
            .delete_on_termination(true)
            .build();
        let boot = EbsBlockDevice::builder().encrypted(true).volume_type(VolumeType::Gp3).delete_on_termination(false).build();
        let created = client
            .run_instances()
            .client_token(request.owner.to_string())
            .image_id(&launch.image)
            .instance_type(InstanceType::from(self.instance_type.as_str()))
            .min_count(1)
            .max_count(1)
            .network_interfaces(interface)
            .metadata_options(InstanceMetadataOptionsRequest::builder().http_tokens(HttpTokensState::Required).build())
            .tag_specifications(TagSpecification::builder().resource_type(ResourceType::Instance).tags(tag("Name", request.name)).tags(tag(OWNER_TAG, &request.owner.to_string())).build())
            .tag_specifications(owner_tags(ResourceType::Volume, request.owner))
            .tag_specifications(owner_tags(ResourceType::NetworkInterface, request.owner))
            .block_device_mappings(BlockDeviceMapping::builder().device_name(root).ebs(boot).build())
            .set_key_name(launch.ssh_key.clone())
            .user_data(base64::engine::general_purpose::STANDARD.encode(user_data(&launch.user, request.public_key)))
            .send()
            .await
            .map_err(write_error("launch the EC2 instance"))?;
        let id = created.instances().iter().exactly_one().ok().and_then(types::Instance::instance_id).ok_or_else(|| ProviderError::incomplete(PROVIDER, request.name).unconfirmed())?;
        Ok(Receipt::new(id, Some(id.to_owned()), request.owner, None))
    }

    async fn adopt(&self, machine: &Observation<Instance>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { self.region.mark(&machine.identity.id, owner).await }

    async fn set_power(&self, machine: &Observation<Instance>, running: bool, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (client, id) = (&self.region.client, &machine.identity.id);
        if running {
            client.start_instances().instance_ids(id).send().await.map(drop).map_err(write_error("start the EC2 instance"))
        } else {
            client.stop_instances().instance_ids(id).send().await.map(drop).map_err(write_error("stop the EC2 instance"))
        }?;
        Ok(Some(Effect::Power(running).on(id)))
    }

    async fn resize(&self, machine: &Observation<Instance>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &machine.identity.id;
        let size = AttributeValue::builder().value(&self.instance_type).build();
        self.region.client.modify_instance_attribute().instance_id(id).instance_type(size).send().await.map_err(write_error("resize the EC2 instance"))?;
        Ok(Some(Effect::Resize(self.instance_type.clone()).on(id)))
    }

    async fn retain_disks(&self, machine: &Observation<Instance>, retention: DiskDisposition, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &machine.identity.id;
        let changed = machine.observed.disks.iter().map(|disk| (disk, retention.for_disk(disk))).filter(|(disk, wanted)| disk.retention != *wanted).map(|(disk, wanted)| {
            let device = disk.interface.clone().filter(|_| disk.id.is_some()).ok_or_else(|| refused(id, "the provider deletes its boot storage with it"))?;
            let ebs = EbsInstanceBlockDeviceSpecification::builder().delete_on_termination(wanted == DiskRetention::Delete).build();
            Ok(InstanceBlockDeviceMappingSpecification::builder().device_name(device).ebs(ebs).build())
        });
        let changed = changed.collect::<Result<Vec<_>, ProviderError>>()?;
        let request = self.region.client.modify_instance_attribute().instance_id(id).set_block_device_mappings(Some(changed));
        request.send().await.map_err(write_error("change the EBS volumes' termination policy"))?;
        Ok(Some(Effect::DiskRetention(retention).on(id)))
    }

    async fn delete(&self, machine: &Observation<Instance>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &machine.identity.id;
        self.region.client.terminate_instances().instance_ids(id).send().await.map_err(write_error("terminate the EC2 instance"))?;
        Ok(Some(Effect::Delete.on(id)))
    }
}

impl Machines {
    async fn subnet<'request>(&self, launch: &'request Launch, request: &CreateRequest<'request>) -> Result<&'request str, ProviderError> {
        let id = match (launch.subnet.as_deref(), request.network.map(|network| network.subnet.as_str())) {
            (Some(declared), Some(prepared)) if declared != prepared => Err(refused(declared, "the declared subnet differs from the prepared one")),
            (declared, prepared) => declared.or(prepared).ok_or_else(|| refused(request.name, "an instance needs a subnet or a prepared network")),
        }?;
        let found = self.region.client.describe_subnets().subnet_ids(id).send().await.map_err(read_error("read the EC2 launch subnet"))?;
        let is_usable = found.subnets().first().is_some_and(|subnet| {
            request.network.is_none_or(|network| subnet.vpc_id() == Some(&network.network))
                && (self.region.zone.is_none() || [subnet.availability_zone_id(), subnet.availability_zone()].contains(&self.region.zone.as_deref()))
        });
        is_usable.then_some(id).ok_or_else(|| refused(id, "the subnet is in another network or Availability Zone"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [INSTANCES]

fn describe(native: &types::Instance) -> Result<Observation<Instance>, ProviderError> {
    let missing = || ProviderError::incomplete(PROVIDER, native.instance_id().unwrap_or("an EC2 instance"));
    let id = native.instance_id().ok_or_else(missing)?;
    let ephemeral = (native.root_device_type() != Some(&DeviceType::Ebs)).then_some(MachineDisk { id: None, interface: None, retention: DiskRetention::Delete, boot: true });
    let disks = native.block_device_mappings().iter().filter_map(|mapping| {
        let volume = mapping.ebs()?;
        let retention = if volume.delete_on_termination() == Some(true) { DiskRetention::Delete } else { DiskRetention::Retain };
        Some(MachineDisk {
            id: EbsInstanceBlockDevice::volume_id(volume).map(str::to_owned),
            interface: mapping.device_name().map(str::to_owned),
            retention,
            boot: mapping.device_name() == native.root_device_name(),
        })
    });
    let interfaces = native.network_interfaces().iter().filter_map(|interface| {
        let primary = interface.attachment().is_some_and(|attachment| attachment.device_index() == Some(0) && attachment.network_card_index().unwrap_or_default() == 0);
        Some(NetworkInterface { id: interface.network_interface_id()?.to_owned(), primary })
    });
    let observed = Instance {
        size: native.instance_type().ok_or_else(missing)?.as_str().to_owned(),
        hardware: Hardware::default(),
        power: match state(native).ok_or_else(missing)? {
            InstanceStateName::Pending => PowerState::Starting,
            InstanceStateName::Running => PowerState::Running,
            InstanceStateName::Stopping => PowerState::Stopping,
            InstanceStateName::Stopped => PowerState::Stopped,
            InstanceStateName::ShuttingDown => PowerState::Deleting,
            _ => PowerState::Unknown,
        },
        disks: ephemeral.into_iter().chain(disks).collect(),
        interfaces: interfaces.collect(),
    };
    Ok(Observation::new(id, id, tagged_owner(native.tags()), true, observed))
}

fn state(native: &types::Instance) -> Option<&InstanceStateName> { native.state()?.name() }

impl Region {
    async fn addresses(&self, native: &types::Instance) -> Result<(Vec<IpAddr>, Vec<IpAddr>), ProviderError> {
        let undecoded = ProviderError::sdk(PROVIDER, "decode an EC2 address");
        let interfaces = native.network_interfaces();
        let secondary = || interfaces.iter().flat_map(InstanceNetworkInterface::private_ip_addresses);
        let associations = interfaces.iter().filter_map(InstanceNetworkInterface::association).chain(secondary().filter_map(InstancePrivateIpAddress::association));
        let public = native.public_ip_address().into_iter().chain(associations.filter_map(InstanceNetworkInterfaceAssociation::public_ip)).map(Either::Left);
        let private = interfaces.iter().filter_map(InstanceNetworkInterface::private_ip_address).chain(secondary().filter_map(InstancePrivateIpAddress::private_ip_address)).map(Either::Right);
        let ipv4 = public.chain(native.private_ip_address().map(Either::Right)).chain(private).map(|ip| ip.map_either(str::parse::<Ipv4Addr>, str::parse::<Ipv4Addr>).factor_err());
        let ipv4 = ipv4.collect::<Result<Vec<_>, _>>().map_err(&undecoded)?.into_iter().map(|ip| ip.map_either(IpAddr::V4, IpAddr::V4));
        let ipv6 = interfaces.iter().flat_map(|interface| interface.ipv6_addresses().iter().filter_map(InstanceIpv6Address::ipv6_address).map(|ip| (interface.subnet_id().unwrap_or_default(), ip)));
        let ipv6 = ipv6.map(|(subnet, ip)| Ok((subnet, ip.parse::<Ipv6Addr>()?))).collect::<Result<Vec<_>, core::net::AddrParseError>>().map_err(&undecoded)?;
        let ids = ipv6.iter().map(|(subnet, _)| (*subnet).to_owned()).unique().collect::<Vec<_>>();
        let subnets = OptionFuture::from((!ids.is_empty()).then(|| self.client.describe_subnets().set_subnet_ids(Some(ids)).into_paginator().items().send().try_collect()));
        let subnets = subnets.await.transpose().map_err(read_error("read the EC2 IPv6 subnets"))?.unwrap_or_default();
        let is_public = |block: &SubnetIpv6CidrBlockAssociation| match (block.ipv6_address_attribute(), block.ip_source()) {
            (Some(attribute), _) => *attribute == Ipv6AddressAttribute::Public,
            (None, source) => matches!(source, Some(IpSource::Amazon | IpSource::Byoip)),
        };
        let ranges = subnets
            .iter()
            .flat_map(Subnet::ipv6_cidr_block_association_set)
            .filter(|block| block.ipv6_cidr_block_state().and_then(|held| held.state()) == Some(&SubnetCidrBlockStateCode::Associated))
            .filter_map(|block| Some((block.ipv6_cidr_block()?.parse::<Ipv6Net>().ok()?, is_public(block))))
            .collect::<BTreeMap<_, _>>();
        let ipv6 = ipv6.into_iter().map(|(_, ip)| {
            let is_reachable = ranges.iter().any(|(range, reachable)| *reachable && range.contains(&ip));
            if is_reachable { Either::Left(IpAddr::V6(ip)) } else { Either::Right(IpAddr::V6(ip)) }
        });
        Ok(ipv4.chain(ipv6).unique().partition_map(core::convert::identity))
    }

    pub(crate) async fn mark(&self, id: &str, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.client.create_tags().resources(id).tags(tag(OWNER_TAG, &owner.to_string())).send().await.map_err(write_error("tag the EC2 resource with its owner"))?;
        Ok(Some(Effect::Adopt(owner).on(id)))
    }
}

fn tag(key: &str, value: &str) -> Tag { Tag::builder().key(key).value(value).build() }

pub(crate) fn owner_tags(resource: ResourceType, owner: Uuid) -> TagSpecification { TagSpecification::builder().resource_type(resource).tags(tag(OWNER_TAG, &owner.to_string())).build() }

pub(crate) fn tagged_owner(tags: &[Tag]) -> Option<Uuid> { tags.iter().find(|tag| tag.key() == Some(OWNER_TAG))?.value()?.parse().ok() }

// --- [REQUESTS]

pub(crate) fn selection(id_filter: &str, lookup: Lookup<'_>) -> Filter {
    match lookup {
        Lookup::Id(id) => filter(id_filter, id),
        Lookup::Owner(owner) => filter(&format!("tag:{OWNER_TAG}"), &owner.to_string()),
    }
}

pub(crate) fn own_account(lookup: Lookup<'_>) -> Option<Vec<String>> { matches!(lookup, Lookup::Owner(_)).then(|| vec!["self".to_owned()]) }

pub(crate) fn filter(name: &str, value: &str) -> Filter { Filter::builder().name(name).values(value).build() }

pub(crate) fn unique<T>(found: impl IntoIterator<Item = T>, lookup: Lookup<'_>) -> Result<Option<T>, ProviderError> {
    found.into_iter().at_most_one().map_err(|_| ProviderError::ambiguous(PROVIDER, lookup))
}

pub(crate) fn once() -> Builder { Builder::new().retry_config(RetryConfig::disabled()) }

pub(crate) fn refused(resource: impl core::fmt::Display, reason: &'static str) -> ProviderError { ProviderError::configuration(PROVIDER, resource, reason) }
