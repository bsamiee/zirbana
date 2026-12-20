use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::collections::BTreeMap;

use aws_sdk_ec2::Client;
use aws_sdk_ec2::error::ProvideErrorMetadata;
use aws_sdk_ec2::types::{
    AttributeValue, BlockDeviceMapping, DeviceType, EbsBlockDevice, Filter, HttpTokensState, InstanceIpv6Address, InstanceMetadataOptionsRequest, InstanceNetworkInterface,
    InstanceNetworkInterfaceAssociation, InstanceNetworkInterfaceSpecification, InstancePrivateIpAddress, InstanceStateName, InstanceType, IpSource, Ipv6AddressAttribute, ResourceType, Subnet,
    SubnetCidrBlockState, SubnetCidrBlockStateCode, Tag, TagSpecification, VolumeType,
};
use aws_types::SdkConfig;
use aws_types::request_id::RequestId;
use base64::Engine;
use futures::future::{self, OptionFuture};
use ipnet::Ipv6Net;
use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_document::machine::StorageDisposition;
use zirbana_document::provider::aws::{Ec2, Launch};

use super::{ALLOCATION_LABEL, Instance, PowerState, cloud_init};
use crate::account::Provider;
use crate::capacity::{Hardware, aws};
use crate::error::{VendorsError, aws_error, aws_mutation, sdk};

mod addresses;
pub(super) mod assets;
mod storage;

// --- [ALLOCATION] -----------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ec2Allocation {
    pub id: String,
    pub reservation: Option<String>,
    pub request: Option<String>,
}

impl Ec2Allocation {
    #[must_use]
    pub fn id(&self) -> &str { &self.id }
}

pub(super) async fn allocate(spec: &Ec2, launch: &Launch, name: &str, identity: Uuid, public_key: &str, attachment: Option<(&str, &str)>, config: SdkConfig) -> Result<Ec2Allocation, VendorsError> {
    let provider = Provider::Aws;
    let client = client(spec, &config)?;
    let subnet = subnet(&client, spec, launch, attachment).await?;
    let response = client.describe_images().image_ids(&launch.ami).send().await.map_err(aws_error("read the EC2 boot image"))?;
    let root = response
        .images()
        .iter()
        .find(|image| image.image_id() == Some(launch.ami.as_str()) && image.root_device_type() == Some(&DeviceType::Ebs))
        .and_then(|image| image.root_device_name())
        .ok_or_else(|| sdk(provider, "resolve the EC2 boot device")(format!("{} has no reported EBS root device", launch.ami)))?;
    let user_data = base64::engine::general_purpose::STANDARD.encode(cloud_init(&launch.user, public_key));
    let interface = InstanceNetworkInterfaceSpecification::builder()
        .device_index(0)
        .subnet_id(subnet)
        .set_associate_public_ip_address(launch.public_ip)
        .set_groups((!launch.security_groups.is_empty()).then(|| launch.security_groups.clone()))
        .delete_on_termination(true)
        .build();
    let token = identity.to_string();
    let created = client
        .run_instances()
        .client_token(&token)
        .image_id(&launch.ami)
        .instance_type(InstanceType::from(spec.instance_type.as_str()))
        .min_count(1)
        .max_count(1)
        .network_interfaces(interface)
        .metadata_options(InstanceMetadataOptionsRequest::builder().http_tokens(HttpTokensState::Required).build())
        .tag_specifications(
            TagSpecification::builder()
                .resource_type(ResourceType::Instance)
                .tags(Tag::builder().key("Name").value(name).build())
                .tags(Tag::builder().key(ALLOCATION_LABEL).value(&token).build())
                .build(),
        )
        .tag_specifications(TagSpecification::builder().resource_type(ResourceType::Volume).tags(Tag::builder().key(ALLOCATION_LABEL).value(&token).build()).build())
        .tag_specifications(TagSpecification::builder().resource_type(ResourceType::NetworkInterface).tags(Tag::builder().key(ALLOCATION_LABEL).value(&token).build()).build())
        .block_device_mappings(BlockDeviceMapping::builder().device_name(root).ebs(EbsBlockDevice::builder().encrypted(true).volume_type(VolumeType::Gp3).delete_on_termination(false).build()).build())
        .set_key_name(launch.ssh_key.clone())
        .user_data(user_data)
        .send()
        .await
        .map_err(aws_mutation("launch the EC2 instance"))?;
    let id = match created.instances() {
        [instance] => instance.instance_id(),
        _ => None,
    }
    .ok_or_else(|| VendorsError::unconfirmed(sdk(provider, "read the EC2 launch receipt")(format!("no single instance ID for request {token}"))))?;
    Ok(Ec2Allocation { id: id.to_owned(), reservation: created.reservation_id().map(str::to_owned), request: created.request_id().map(str::to_owned) })
}

async fn subnet<'native>(client: &Client, spec: &Ec2, launch: &'native Launch, attachment: Option<(&str, &'native str)>) -> Result<&'native str, VendorsError> {
    let provider = Provider::Aws;
    let declared = launch.subnet.as_deref();
    let id = match (declared, attachment) {
        (Some(id), Some((_, bound))) if id != bound => Err(sdk(provider, "resolve the EC2 launch subnet")(format!("declared subnet {id} differs from prepared subnet {bound}"))),
        (Some(id), _) | (None, Some((_, id))) => Ok(id),
        (None, None) => Err(sdk(provider, "resolve the EC2 launch subnet")("no explicit subnet or prepared network attachment")),
    }?;
    let response = client.describe_subnets().subnet_ids(id).send().await.map_err(aws_error("read the EC2 launch subnet"))?;
    let found = response.subnets().iter().find(|subnet| subnet.subnet_id() == Some(id)).ok_or_else(|| sdk(provider, "read the EC2 launch subnet")(format!("{id} was absent from the response")))?;
    let wanted_vpc = attachment.map(|(vpc, _)| vpc);
    let () = (wanted_vpc.is_none_or(|vpc| found.vpc_id() == Some(vpc))
        && spec.zone.as_deref().is_none_or(|zone| [Subnet::availability_zone_id(found), Subnet::availability_zone(found)].contains(&Some(zone))))
    .then_some(())
    .ok_or_else(|| {
        let actual_vpc = found.vpc_id().unwrap_or("unreported VPC");
        let actual_zone = found.availability_zone_id().or_else(|| found.availability_zone()).unwrap_or("unreported zone");
        let expected_vpc = wanted_vpc.unwrap_or("any VPC");
        let expected_zone = spec.zone.as_deref().unwrap_or("any zone");
        sdk(provider, "match the EC2 launch subnet")(format!("{id} is in {actual_vpc}/{actual_zone}, expected {expected_vpc}/{expected_zone}"))
    })?;
    Ok(id)
}

pub(super) async fn recover(spec: &Ec2, identity: Uuid, config: SdkConfig) -> Result<Option<Ec2Allocation>, VendorsError> {
    let token = identity.to_string();
    let client = client(spec, &config)?;
    let reservations = client
        .describe_instances()
        .filters(Filter::builder().name("client-token").values(&token).build())
        .into_paginator()
        .items()
        .send()
        .try_collect()
        .await
        .map_err(aws_error("recover the EC2 launch"))?;
    match reservations
        .iter()
        .flat_map(|reservation| reservation.instances().iter().filter(|instance| instance.client_token() == Some(token.as_str())).map(move |instance| (reservation, instance)))
        .at_most_one()
    {
        Ok(None) => Ok(None),
        Ok(Some((reservation, instance))) => {
            let id = instance.instance_id().ok_or_else(|| sdk(Provider::Aws, "identify the recovered EC2 instance")(format!("no instance ID for request {token}")))?;
            match instance.state().and_then(|state| state.name()) {
                Some(InstanceStateName::ShuttingDown | InstanceStateName::Terminated) => Err(sdk(Provider::Aws, "recover a live EC2 allocation")(format!("{id} for request {token} was terminated"))),
                _ => {
                    let _zone = location(spec, instance)?;
                    require_owner(instance, id, identity)?;
                    Ok(Some(Ec2Allocation { id: id.to_owned(), reservation: reservation.reservation_id().map(str::to_owned), request: None }))
                }
            }
        }
        Err(_) => Err(sdk(Provider::Aws, "recover the EC2 launch")(format!("more than one instance has client token {token}"))),
    }
}

fn location<'native>(spec: &Ec2, instance: &'native aws_sdk_ec2::types::Instance) -> Result<Option<&'native str>, VendorsError> {
    let placement = instance.placement();
    let zone_id = placement.and_then(aws_sdk_ec2::types::Placement::availability_zone_id);
    let zone_name = placement.and_then(aws_sdk_ec2::types::Placement::availability_zone);
    match spec.zone.as_deref() {
        Some(wanted) if zone_id != Some(wanted) && zone_name != Some(wanted) => Err(sdk(Provider::Aws, "match the EC2 instance's Availability Zone")(format!(
            "{} is in {}, expected {wanted}",
            instance.instance_id().unwrap_or("the returned instance"),
            zone_id.or(zone_name).unwrap_or("an unreported zone")
        ))),
        _ => Ok(zone_id.or(zone_name)),
    }
}

fn client(spec: &Ec2, config: &SdkConfig) -> Result<Client, VendorsError> {
    let region = config.region().map(AsRef::as_ref);
    (region == Some(spec.region.as_str()))
        .then(|| Client::new(config))
        .ok_or_else(|| sdk(Provider::Aws, "match the EC2 client region")(format!("configured region {region:?}, expected {}", spec.region)))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ec2Change {
    pub instance: String,
    pub owner: Uuid,
    pub request: Option<String>,
    effect: Effect,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Effect {
    Adoption,
    Power(bool),
    Resize(String),
    Storage(StorageDisposition),
    Retirement,
}

impl Ec2Change {
    fn observed(response: &impl RequestId, instance: &str, owner: Uuid, effect: Effect) -> Self {
        Self { instance: instance.to_owned(), owner, request: response.request_id().map(str::to_owned), effect }
    }
}

// --- [OPERATIONS] -----------------------------------------------------------------------

pub(super) async fn adopt(spec: &Ec2, id: &str, ownership: Uuid, config: SdkConfig) -> Result<Option<Ec2Change>, VendorsError> {
    let client = client(spec, &config)?;
    let current = existing(&client, id).await?;
    let () = location(spec, &current).map(|_| ())?;
    let tag_value = ownership.to_string();
    match owner(&current) {
        Some(tag) if tag.value() == Some(tag_value.as_str()) => Ok(None),
        Some(tag) => Err(sdk(Provider::Aws, "adopt the EC2 instance")(format!("{id} already has recorded owner {}", tag.value().unwrap_or("an unreported owner")))),
        None => {
            reject_terminal(id, current.state().and_then(|state| state.name()), "adopt the EC2 instance")?;
            let response = client.create_tags().resources(id).tags(Tag::builder().key(ALLOCATION_LABEL).value(tag_value).build()).send().await.map_err(aws_mutation("adopt the EC2 instance"))?;
            Ok(Some(Ec2Change::observed(&response, id, ownership, Effect::Adoption)))
        }
    }
}

pub(super) async fn adopted(spec: &Ec2, id: &str, ownership: Uuid, config: SdkConfig) -> Result<bool, VendorsError> {
    let current = existing(&client(spec, &config)?, id).await?;
    let () = location(spec, &current).map(|_| ())?;
    Ok(owner(&current).and_then(Tag::value) == Some(ownership.to_string().as_str()))
}

fn owner(current: &aws_sdk_ec2::types::Instance) -> Option<&Tag> { current.tags().iter().find(|tag| tag.key() == Some(ALLOCATION_LABEL)) }

pub(super) async fn power(spec: &Ec2, (id, ownership): (&str, Uuid), running: bool, config: SdkConfig) -> Result<Option<Ec2Change>, VendorsError> {
    let client = client(spec, &config)?;
    let current = owned(spec, &client, id, ownership).await?;
    let state = current.state().and_then(|state| state.name());
    match (state, running) {
        (Some(InstanceStateName::Running | InstanceStateName::Pending), true) | (Some(InstanceStateName::Stopped | InstanceStateName::Stopping), false) => Ok(None),
        (Some(InstanceStateName::Stopped), true) => {
            let response = client.start_instances().instance_ids(id).send().await.map_err(aws_mutation("start the EC2 instance"))?;
            Ok(Some(Ec2Change::observed(&response, id, ownership, Effect::Power(true))))
        }
        (Some(InstanceStateName::Running), false) => {
            persistent_storage(&current)?;
            let response = client.stop_instances().instance_ids(id).send().await.map_err(aws_mutation("stop the EC2 instance"))?;
            Ok(Some(Ec2Change::observed(&response, id, ownership, Effect::Power(false))))
        }
        _ => Err(sdk(Provider::Aws, "change the EC2 instance's power state")(format!("{id} is {}", state_label(state)))),
    }
}

pub(super) async fn resize(spec: &Ec2, (id, ownership): (&str, Uuid), config: SdkConfig) -> Result<Option<Ec2Change>, VendorsError> {
    let client = client(spec, &config)?;
    let current = owned(spec, &client, id, ownership).await?;
    let kind = current.instance_type().map(InstanceType::as_str);
    let state = current.state().and_then(|state| state.name());
    reject_terminal(id, state, "resize the EC2 instance")?;
    match state {
        _ if kind.is_some_and(|actual| actual.eq_ignore_ascii_case(&spec.instance_type)) => Ok(None),
        Some(InstanceStateName::Stopped) if current.root_device_type() == Some(&DeviceType::Ebs) => {
            let response = client
                .modify_instance_attribute()
                .instance_id(id)
                .instance_type(AttributeValue::builder().value(&spec.instance_type).build())
                .send()
                .await
                .map_err(aws_mutation("resize the stopped EC2 instance"))?;
            Ok(Some(Ec2Change::observed(&response, id, ownership, Effect::Resize(spec.instance_type.clone()))))
        }
        _ => Err(sdk(Provider::Aws, "resize the EC2 instance")(format!("{id} needs an EBS-backed boot disk and stopped state, found {}", state_label(state)))),
    }
}

pub(super) async fn prepare_retirement(spec: &Ec2, (id, ownership): (&str, Uuid), disposition: StorageDisposition, config: SdkConfig) -> Result<Option<Ec2Change>, VendorsError> {
    let client = client(spec, &config)?;
    let Some(current) = find(&client, id).await? else { return Ok(None) };
    let _zone = location(spec, &current)?;
    match current.state().and_then(|state| state.name()) {
        Some(InstanceStateName::Terminated) => Ok(None),
        Some(InstanceStateName::ShuttingDown) => require_owner(&current, id, ownership).map(|()| None),
        _ => {
            require_owner(&current, id, ownership)?;
            persistent_storage(&current)?;
            storage::disposition(&client, &current, ownership, disposition).await.map(|result| result.map(|response| Ec2Change::observed(&response, id, ownership, Effect::Storage(disposition))))
        }
    }
}

pub(super) async fn retire(spec: &Ec2, (id, ownership): (&str, Uuid), storage: StorageDisposition, config: SdkConfig) -> Result<Option<Ec2Change>, VendorsError> {
    let client = client(spec, &config)?;
    let Some(current) = find(&client, id).await? else { return Ok(None) };
    let _zone = location(spec, &current)?;
    let state = current.state().and_then(|state| state.name());
    match state {
        Some(InstanceStateName::Terminated) => Ok(None),
        Some(InstanceStateName::ShuttingDown) => require_owner(&current, id, ownership).map(|()| None),
        Some(InstanceStateName::Stopped) => {
            require_owner(&current, id, ownership)?;
            persistent_storage(&current)?;
            storage::prepared(&client, &current, ownership, storage).await?;
            let response = client.terminate_instances().instance_ids(id).send().await.map_err(aws_mutation("retire the stopped EC2 instance"))?;
            Ok(Some(Ec2Change::observed(&response, id, ownership, Effect::Retirement)))
        }
        _ => Err(sdk(Provider::Aws, "retire the EC2 instance")(format!("{id} must be stopped, found {}", state_label(state)))),
    }
}

fn persistent_storage(instance: &aws_sdk_ec2::types::Instance) -> Result<(), VendorsError> {
    (instance.root_device_type() == Some(&DeviceType::Ebs)).then_some(()).ok_or_else(|| sdk(Provider::Aws, "preserve the EC2 boot storage")("the instance has no reported EBS boot volume"))
}

pub(super) async fn change_ready(spec: &Ec2, receipt: &Ec2Change, config: SdkConfig) -> Result<bool, VendorsError> {
    if receipt.effect == Effect::Retirement {
        return retired(spec, (&receipt.instance, receipt.owner), config).await;
    }
    let client = client(spec, &config)?;
    let held = existing(&client, &receipt.instance).await?;
    let _zone = location(spec, &held)?;
    let state = held.state().and_then(|state| state.name());
    match &receipt.effect {
        Effect::Adoption => match owner(&held).and_then(Tag::value) {
            None => reject_terminal(&receipt.instance, state, "confirm EC2 instance adoption").map(|()| false),
            Some(_) => require_owner(&held, &receipt.instance, receipt.owner).map(|()| true),
        },
        effect => {
            require_owner(&held, &receipt.instance, receipt.owner)?;
            reject_terminal(&receipt.instance, state, "confirm the EC2 instance change")?;
            Ok(match effect {
                Effect::Power(true) => state == Some(&InstanceStateName::Running),
                Effect::Power(false) => state == Some(&InstanceStateName::Stopped),
                Effect::Resize(size) => held.instance_type().is_some_and(|kind| kind.as_str().eq_ignore_ascii_case(size)),
                Effect::Storage(disposition) => storage::settled(&held, *disposition),
                Effect::Adoption | Effect::Retirement => false,
            })
        }
    }
}

pub(super) async fn retired(spec: &Ec2, (id, ownership): (&str, Uuid), config: SdkConfig) -> Result<bool, VendorsError> {
    match find(&client(spec, &config)?, id).await? {
        None => Ok(true),
        Some(instance) => {
            let () = location(spec, &instance).map(|_| ())?;
            match instance.state().and_then(|state| state.name()) {
                Some(InstanceStateName::Terminated) => Ok(true),
                _ => require_owner(&instance, id, ownership).map(|()| false),
            }
        }
    }
}


pub(super) async fn find(client: &Client, id: &str) -> Result<Option<aws_sdk_ec2::types::Instance>, VendorsError> {
    let error = aws_error("describe the EC2 instance");
    match client.describe_instances().instance_ids(id).send().await {
        Ok(response) => {
            let found = response.reservations.into_iter().flatten().flat_map(|reservation| reservation.instances.into_iter().flatten());
            found
                .exactly_one()
                .ok()
                .filter(|instance| instance.instance_id() == Some(id))
                .map(Some)
                .ok_or_else(|| sdk(Provider::Aws, "identify the EC2 instance")(format!("no single instance matches {id} in the successful response")))
        }
        Err(source) if source.as_service_error().and_then(ProvideErrorMetadata::code) == Some("InvalidInstanceID.NotFound") => Ok(None),
        Err(source) => Err(error(source)),
    }
}

async fn existing(client: &Client, id: &str) -> Result<aws_sdk_ec2::types::Instance, VendorsError> {
    find(client, id).await?.ok_or_else(|| VendorsError::MissingInstance { provider: Provider::Aws, id: id.to_owned() })
}

async fn owned(spec: &Ec2, client: &Client, id: &str, ownership: Uuid) -> Result<aws_sdk_ec2::types::Instance, VendorsError> {
    let instance = existing(client, id).await?;
    location(spec, &instance)?;
    require_owner(&instance, id, ownership)?;
    Ok(instance)
}

fn state_label(state: Option<&InstanceStateName>) -> &str { state.map_or("an unreported state", InstanceStateName::as_str) }

fn reject_terminal(id: &str, state: Option<&InstanceStateName>, operation: &'static str) -> Result<(), VendorsError> {
    match state {
        Some(terminal @ (InstanceStateName::ShuttingDown | InstanceStateName::Terminated)) => Err(sdk(Provider::Aws, operation)(format!("{id} is {}", terminal.as_str()))),
        _ => Ok(()),
    }
}

fn require_owner(instance: &aws_sdk_ec2::types::Instance, id: &str, ownership: Uuid) -> Result<(), VendorsError> {
    (owner(instance).and_then(Tag::value) == Some(ownership.to_string().as_str()))
        .then_some(())
        .ok_or_else(|| sdk(Provider::Aws, "observe EC2 instance ownership")(format!("{id} does not belong to {ownership}")))
}

pub(super) async fn observe(spec: &Ec2, id: &str, config: SdkConfig) -> Result<Instance, VendorsError> {
    let provider = Provider::Aws;
    let client = client(spec, &config)?;
    let region = spec.region.clone();
    let found = existing(&client, id).await?;
    let missing = |field| sdk(provider, "read EC2 instance details")(format!("{id} has no {field}"));
    let instance_id = found.instance_id().ok_or_else(|| missing("instance ID"))?;
    let status = found.state().and_then(|state| state.name()).ok_or_else(|| missing("state"))?;
    let size = found.instance_type().ok_or_else(|| missing("instance type"))?;
    let zone = location(spec, &found)?;
    let nics = found.network_interfaces();
    let secondary = nics.iter().flat_map(InstanceNetworkInterface::private_ip_addresses);
    let association = nics.iter().filter_map(|nic| nic.association()).chain(secondary.clone().filter_map(InstancePrivateIpAddress::association));
    let public_ipv4 = found.public_ip_address().into_iter().chain(association.filter_map(InstanceNetworkInterfaceAssociation::public_ip));
    let private_ipv4 = found.private_ip_address().into_iter().chain(nics.iter().filter_map(|nic| nic.private_ip_address())).chain(secondary.filter_map(InstancePrivateIpAddress::private_ip_address));
    let parse = |ip: &str| ip.parse::<Ipv4Addr>().map(IpAddr::V4);
    let ipv4 = public_ipv4
        .map(Either::Left)
        .chain(private_ipv4.map(Either::Right))
        .map(|ip| ip.map_either(parse, parse).factor_err())
        .collect::<Result<Vec<_>, _>>()
        .map_err(sdk(provider, "decode an EC2 IPv4 address"))?;
    let ipv6 = found
        .ipv6_address()
        .map(|ip| (found.subnet_id(), ip))
        .into_iter()
        .chain(nics.iter().flat_map(|nic| nic.ipv6_addresses().iter().filter_map(InstanceIpv6Address::ipv6_address).map(move |ip| (nic.subnet_id(), ip))))
        .map(|(subnet, ip)| {
            let subnet = subnet.ok_or_else(|| missing("subnet ID for an IPv6 address"))?;
            let ip = ip.parse::<Ipv6Addr>().map_err(sdk(provider, "decode an EC2 IPv6 address"))?;
            Ok::<_, VendorsError>((subnet, ip))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let subnets = OptionFuture::from(
        (!ipv6.is_empty())
            .then(|| client.describe_subnets().set_subnet_ids(Some(ipv6.iter().map(|(subnet, _)| (*subnet).to_owned()).unique().collect())).into_paginator().items().send().try_collect()),
    );
    let (subnets, specification) = future::join(subnets, aws::specification(&client, size, &region)).await;
    let subnets = subnets.transpose().map_err(aws_error("read the EC2 IPv6 subnets"))?.unwrap_or_default();
    let hardware = specification.as_ref().map_or_else(Hardware::unread, aws::hardware);
    let cpus = found
        .cpu_options()
        .and_then(|options| {
            let cores = u32::try_from(options.core_count()?).ok()?;
            let threads = u32::try_from(options.threads_per_core()?).ok()?;
            cores.checked_mul(threads).filter(|&cpus| cpus > 0)
        })
        .or(hardware.vcpus);
    let prefixes = subnets
        .iter()
        .filter_map(|subnet| {
            let blocks = subnet.ipv6_cidr_block_association_set().iter().filter_map(|block| {
                (!matches!(block.ipv6_cidr_block_state().and_then(SubnetCidrBlockState::state), Some(SubnetCidrBlockStateCode::Disassociated | SubnetCidrBlockStateCode::Failed))).then_some(())?;
                let cidr = block.ipv6_cidr_block()?.parse::<Ipv6Net>().ok()?;
                Some((cidr, block.ipv6_address_attribute(), block.ip_source()))
            });
            Some((subnet.subnet_id()?, blocks.collect::<Vec<_>>()))
        })
        .collect::<BTreeMap<_, _>>();
    let ipv6 = ipv6
        .into_iter()
        .map(|(subnet, ip)| {
            let (_, attribute, source) = prefixes
                .get(subnet)
                .into_iter()
                .flatten()
                .find(|(cidr, _, _)| cidr.contains(&ip))
                .ok_or_else(|| sdk(provider, "match the EC2 IPv6 address to its subnet")(format!("{ip} was not in a reported CIDR for {subnet}")))?;
            match (attribute, source) {
                (Some(Ipv6AddressAttribute::Public), _) | (None, Some(IpSource::Amazon | IpSource::Byoip)) => Ok(Either::Left(IpAddr::V6(ip))),
                (Some(Ipv6AddressAttribute::Private), _) | (None, Some(IpSource::None)) => Ok(Either::Right(IpAddr::V6(ip))),
                _ => Err(sdk(provider, "read EC2 IPv6 address scope")(format!("{subnet} did not report a known scope for {ip}"))),
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (public, private) = ipv4.into_iter().chain(ipv6).unique().partition_map(core::convert::identity);
    Ok(Instance {
        id: instance_id.to_owned(),
        state: status.as_str().to_owned(),
        power: match status {
            InstanceStateName::Running => PowerState::Running,
            InstanceStateName::Stopped => PowerState::Stopped,
            InstanceStateName::Pending | InstanceStateName::Stopping | InstanceStateName::ShuttingDown => PowerState::Transitioning,
            _ => PowerState::Unknown,
        },
        region,
        zone: zone.map(str::to_owned),
        size: size.as_str().to_owned(),
        hardware: Hardware { vcpus: cpus, architectures: found.architecture().map_or(hardware.architectures, |arch| vec![aws::architecture(arch.as_str())]), ..hardware },
        public,
        private,
    })
}
