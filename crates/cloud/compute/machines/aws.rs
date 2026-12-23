use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::collections::BTreeMap;

use aws_sdk_ec2::Client;
use aws_sdk_ec2::config::Builder;
use aws_sdk_ec2::config::retry::RetryConfig;
use aws_sdk_ec2::error::ProvideErrorMetadata;
use aws_sdk_ec2::operation::modify_instance_attribute::ModifyInstanceAttributeOutput;
use aws_sdk_ec2::types::{
    AttributeValue, BlockDeviceMapping, DeviceType, EbsBlockDevice, EbsInstanceBlockDevice, EbsInstanceBlockDeviceSpecification, Filter, HttpTokensState, Instance,
    InstanceBlockDeviceMappingSpecification, InstanceIpv6Address, InstanceMetadataOptionsRequest, InstanceNetworkInterface, InstanceNetworkInterfaceAssociation, InstanceNetworkInterfaceSpecification,
    InstancePrivateIpAddress, InstanceStateName, InstanceType, IpSource, Ipv6AddressAttribute, Placement, ResourceType, Subnet, SubnetCidrBlockState, SubnetCidrBlockStateCode, Tag, TagSpecification,
    VolumeType,
};
use aws_types::SdkConfig;
use aws_types::request_id::RequestId;
use base64::Engine;
use futures::future::{self, OptionFuture};
use ipnet::Ipv6Net;
use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::aws::{read_error, write_error};
use zirbana_accounts::{Progress, Provider, ProviderError};

use super::{Change, CreateRequest, DiskRetention, Machine, MachineIdentity, NetworkAttachment, PowerState};
use crate::cloud_init::user_data;
use crate::hardware::{Hardware, architecture};
use crate::resource::{self, Found, Submitted};
use crate::{disks, offers};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const OWNER_TAG: &str = "owner";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Machines {
    pub(crate) client: Client,
    pub(crate) config: SdkConfig,
    pub(crate) region: String,
    pub(crate) zone: Option<String>,
    pub(crate) instance_type: String,
}

impl Machines {
    #[must_use]
    pub fn new(config: SdkConfig, instance_type: String, zone: Option<String>) -> Self {
        let region = config.region().map_or_default(ToString::to_string);
        Self { client: Client::new(&config), config, region, zone, instance_type }
    }

    pub(crate) fn matches_size(&self, machine: &Machine) -> bool { self.instance_type.eq_ignore_ascii_case(&machine.size) }

    pub(crate) async fn read(&self, id: &str) -> Result<Option<Machine>, ProviderError> {
        let provider = Provider::Aws;
        let client = &self.client;
        let Some(found) = find(client, id).await? else { return Ok(None) };
        let missing = |field| ProviderError::sdk(provider, "read EC2 instance details")(format!("{id} has no {field}"));
        let instance_id = found.instance_id().ok_or_else(|| missing("instance ID"))?;
        let status = found.state().and_then(|state| state.name()).ok_or_else(|| missing("state"))?;
        let size = found.instance_type().ok_or_else(|| missing("instance type"))?;
        let zone = require_zone(self.zone.as_deref(), &found)?;
        let nics = found.network_interfaces();
        let secondary = nics.iter().flat_map(InstanceNetworkInterface::private_ip_addresses);
        let association = nics.iter().filter_map(|nic| nic.association()).chain(secondary.clone().filter_map(InstancePrivateIpAddress::association));
        let public_ipv4 = found.public_ip_address().into_iter().chain(association.filter_map(InstanceNetworkInterfaceAssociation::public_ip));
        let private_ipv4 =
            found.private_ip_address().into_iter().chain(nics.iter().filter_map(|nic| nic.private_ip_address())).chain(secondary.filter_map(InstancePrivateIpAddress::private_ip_address));
        let parse = |ip: &str| ip.parse::<Ipv4Addr>().map(IpAddr::V4);
        let ipv4 = public_ipv4
            .map(Either::Left)
            .chain(private_ipv4.map(Either::Right))
            .map(|ip| ip.map_either(parse, parse).factor_err())
            .collect::<Result<Vec<_>, _>>()
            .map_err(ProviderError::sdk(provider, "decode an EC2 IPv4 address"))?;
        let ipv6 = found
            .ipv6_address()
            .map(|ip| (found.subnet_id(), ip))
            .into_iter()
            .chain(nics.iter().flat_map(|nic| nic.ipv6_addresses().iter().filter_map(InstanceIpv6Address::ipv6_address).map(move |ip| (nic.subnet_id(), ip))))
            .map(|(subnet, ip)| {
                let subnet = subnet.ok_or_else(|| missing("subnet ID for an IPv6 address"))?;
                let ip = ip.parse::<Ipv6Addr>().map_err(ProviderError::sdk(provider, "decode an EC2 IPv6 address"))?;
                Ok::<_, ProviderError>((subnet, ip))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let subnets = OptionFuture::from(
            (!ipv6.is_empty())
                .then(|| client.describe_subnets().set_subnet_ids(Some(ipv6.iter().map(|(subnet, _)| (*subnet).to_owned()).unique().collect())).into_paginator().items().send().try_collect()),
        );
        let (subnets, specification) = future::join(subnets, offers::aws::instance_type(client, size, &self.region)).await;
        let subnets = subnets.transpose().map_err(read_error("read the EC2 IPv6 subnets"))?.unwrap_or_default();
        let hardware = specification.as_ref().map_or_else(Hardware::unknown, offers::aws::hardware);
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
                    .ok_or_else(|| ProviderError::sdk(provider, "match the EC2 IPv6 address to its subnet")(format!("{ip} was not in a reported CIDR for {subnet}")))?;
                match (attribute, source) {
                    (Some(Ipv6AddressAttribute::Public), _) | (None, Some(IpSource::Amazon | IpSource::Byoip)) => Ok(Either::Left(IpAddr::V6(ip))),
                    (Some(Ipv6AddressAttribute::Private), _) | (None, Some(IpSource::None)) => Ok(Either::Right(IpAddr::V6(ip))),
                    _ => Err(ProviderError::sdk(provider, "read EC2 IPv6 address scope")(format!("{subnet} did not report a known scope for {ip}"))),
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        let (public, private) = ipv4.into_iter().chain(ipv6).unique().partition_map(core::convert::identity);
        Ok(Some(Machine {
            id: instance_id.to_owned(),
            state: status.as_str().to_owned(),
            power: match status {
                InstanceStateName::Running => PowerState::Running,
                InstanceStateName::Stopped => PowerState::Stopped,
                InstanceStateName::Pending | InstanceStateName::Stopping | InstanceStateName::ShuttingDown => PowerState::Transitioning,
                _ => PowerState::Unknown,
            },
            region: self.region.clone(),
            zone: zone.map(str::to_owned),
            size: size.as_str().to_owned(),
            hardware: Hardware { vcpus: cpus, architectures: found.architecture().map_or(hardware.architectures, |arch| vec![architecture(arch.as_str())]), ..hardware },
            public,
            private,
        }))
    }

    pub(crate) async fn create(&self, launch: &Launch, request: &CreateRequest<'_>, public_key: &str) -> Result<Creation, ProviderError> {
        let provider = Provider::Aws;
        let client = &self.client;
        let subnet = self.subnet(launch, request.network).await?;
        let response = client.describe_images().image_ids(&launch.image).send().await.map_err(read_error("read the EC2 boot image"))?;
        let root = response
            .images()
            .iter()
            .find(|image| image.image_id() == Some(launch.image.as_str()) && image.root_device_type() == Some(&DeviceType::Ebs))
            .and_then(|image| image.root_device_name())
            .ok_or_else(|| ProviderError::sdk(provider, "resolve the EC2 boot device")(format!("{} has no reported EBS root device", launch.image)))?;
        let boot_data = base64::engine::general_purpose::STANDARD.encode(user_data(&launch.user, public_key));
        let interface = InstanceNetworkInterfaceSpecification::builder()
            .device_index(0)
            .subnet_id(subnet)
            .set_associate_public_ip_address(launch.public_ip)
            .set_groups((!launch.security_groups.is_empty()).then(|| launch.security_groups.clone()))
            .delete_on_termination(true)
            .build();
        let token = request.owner.to_string();
        let created = client
            .run_instances()
            .client_token(&token)
            .image_id(&launch.image)
            .instance_type(InstanceType::from(self.instance_type.as_str()))
            .min_count(1)
            .max_count(1)
            .network_interfaces(interface)
            .metadata_options(InstanceMetadataOptionsRequest::builder().http_tokens(HttpTokensState::Required).build())
            .tag_specifications(
                TagSpecification::builder()
                    .resource_type(ResourceType::Instance)
                    .tags(Tag::builder().key("Name").value(request.name).build())
                    .tags(Tag::builder().key(OWNER_TAG).value(&token).build())
                    .build(),
            )
            .tag_specifications(owner_tags(ResourceType::Volume, request.owner))
            .tag_specifications(owner_tags(ResourceType::NetworkInterface, request.owner))
            .block_device_mappings(
                BlockDeviceMapping::builder().device_name(root).ebs(EbsBlockDevice::builder().encrypted(true).volume_type(VolumeType::Gp3).delete_on_termination(false).build()).build(),
            )
            .set_key_name(launch.ssh_key.clone())
            .user_data(boot_data)
            .send()
            .await
            .map_err(write_error("launch the EC2 instance"))?;
        let id = match created.instances() {
            [instance] => instance.instance_id(),
            _ => None,
        }
        .ok_or_else(|| ProviderError::sdk(provider, "read the EC2 launch")(format!("no single instance ID for request {token}")).unconfirmed())?;
        Ok(Creation { id: id.to_owned(), reservation: created.reservation_id().map(str::to_owned), request: created.request_id().map(str::to_owned) })
    }

    async fn subnet<'request>(&self, launch: &'request Launch, attachment: Option<&'request NetworkAttachment>) -> Result<&'request str, ProviderError> {
        let provider = Provider::Aws;
        let declared = launch.subnet.as_deref();
        let id = match (declared, attachment.map(|attachment| attachment.subnet.as_str())) {
            (Some(id), Some(bound)) if id != bound => Err(ProviderError::sdk(provider, "resolve the EC2 launch subnet")(format!("declared subnet {id} differs from prepared subnet {bound}"))),
            (Some(id), _) | (None, Some(id)) => Ok(id),
            (None, None) => Err(ProviderError::sdk(provider, "resolve the EC2 launch subnet")("no explicit subnet or prepared network attachment")),
        }?;
        let response = self.client.describe_subnets().subnet_ids(id).send().await.map_err(read_error("read the EC2 launch subnet"))?;
        let found = response
            .subnets()
            .iter()
            .find(|subnet| subnet.subnet_id() == Some(id))
            .ok_or_else(|| ProviderError::sdk(provider, "read the EC2 launch subnet")(format!("{id} was absent from the response")))?;
        let wanted_vpc = attachment.map(|attachment| attachment.network.as_str());
        (wanted_vpc.is_none_or(|vpc| found.vpc_id() == Some(vpc))
            && self.zone.as_deref().is_none_or(|zone| [Subnet::availability_zone_id(found), Subnet::availability_zone(found)].contains(&Some(zone))))
        .ok_or_else(|| {
            let actual_vpc = found.vpc_id().unwrap_or("unreported VPC");
            let actual_zone = found.availability_zone_id().or_else(|| found.availability_zone()).unwrap_or("unreported zone");
            let expected_vpc = wanted_vpc.unwrap_or("any VPC");
            let expected_zone = self.zone.as_deref().unwrap_or("any zone");
            ProviderError::sdk(provider, "match the EC2 launch subnet")(format!("{id} is in {actual_vpc}/{actual_zone}, expected {expected_vpc}/{expected_zone}"))
        })?;
        Ok(id)
    }

    pub(crate) async fn recover(&self, _launch: &Launch, request: &CreateRequest<'_>, held: Option<&Creation>) -> Result<Option<Creation>, ProviderError> {
        if let Some(held) = held {
            return Ok(Some(held.clone()));
        }
        let token = request.owner.to_string();
        let reservations = self
            .client
            .describe_instances()
            .filters(Filter::builder().name("client-token").values(&token).build())
            .into_paginator()
            .items()
            .send()
            .try_collect()
            .await
            .map_err(read_error("recover the EC2 launch"))?;
        match reservations
            .iter()
            .flat_map(|reservation| reservation.instances().iter().filter(|instance| instance.client_token() == Some(token.as_str())).map(move |instance| (reservation, instance)))
            .at_most_one()
        {
            Ok(None) => Ok(None),
            Ok(Some((reservation, instance))) => {
                let id = instance.instance_id().ok_or_else(|| ProviderError::sdk(Provider::Aws, "identify the recovered EC2 instance")(format!("no instance ID for request {token}")))?;
                match instance.state().and_then(|state| state.name()) {
                    Some(InstanceStateName::ShuttingDown | InstanceStateName::Terminated) =>
                        Err(ProviderError::sdk(Provider::Aws, "recover a live EC2 instance")(format!("{id} for request {token} was terminated"))),
                    _ => {
                        require_zone(self.zone.as_deref(), instance)?;
                        require_owner(instance, id, request.owner)?;
                        Ok(Some(Creation { id: id.to_owned(), reservation: reservation.reservation_id().map(str::to_owned), request: None }))
                    }
                }
            }
            Err(_) => Err(ProviderError::sdk(Provider::Aws, "recover the EC2 launch")(format!("more than one instance has client token {token}"))),
        }
    }

    #[expect(clippy::unused_async, reason = "every provider answers the same call")]
    pub(crate) async fn is_created(&self, _creation: &Creation) -> Result<bool, ProviderError> { Ok(true) }

    pub(crate) async fn adopt(&self, machine: MachineIdentity<'_>, _request: Uuid) -> Result<Submitted, ProviderError> {
        let (id, ownership) = recorded(machine)?;
        let current = existing(&self.client, id).await?;
        require_zone(self.zone.as_deref(), &current)?;
        let tag_value = ownership.to_string();
        match owner(&current) {
            Some(tag) if tag.value() == Some(tag_value.as_str()) => Ok(Submitted::new(id, None)),
            Some(tag) => Err(ProviderError::sdk(Provider::Aws, "adopt the EC2 instance")(format!("{id} already has recorded owner {}", tag.value().unwrap_or("an unreported owner")))),
            None => {
                reject_terminal(id, current.state().and_then(|state| state.name()), "adopt the EC2 instance")?;
                let response = self.client.create_tags().resources(id).tags(Tag::builder().key(OWNER_TAG).value(tag_value).build()).send().await.map_err(write_error("adopt the EC2 instance"))?;
                Ok(Operation::submitted(&response, id, ownership, Effect::Adopt))
            }
        }
    }

    pub(crate) async fn is_adopted(&self, machine: MachineIdentity<'_>) -> Result<bool, ProviderError> {
        let (id, ownership) = recorded(machine)?;
        let current = existing(&self.client, id).await?;
        require_zone(self.zone.as_deref(), &current)?;
        Ok(owner(&current).and_then(Tag::value) == Some(ownership.to_string().as_str()))
    }

    pub(crate) async fn update(&self, machine: MachineIdentity<'_>, change: Change, _request: Uuid) -> Result<Submitted, ProviderError> {
        let target = recorded(machine)?;
        match change {
            Change::Power(running) => self.power(target, running).await,
            Change::Resize => self.resize(target).await,
            Change::DiskRetention(disks) => self.retain_disks(target, disks).await,
        }
    }

    async fn power(&self, (id, ownership): (&str, Uuid), running: bool) -> Result<Submitted, ProviderError> {
        let current = self.owned(id, ownership).await?;
        let state = current.state().and_then(|state| state.name());
        match (state, running) {
            (Some(InstanceStateName::Running | InstanceStateName::Pending), true) | (Some(InstanceStateName::Stopped | InstanceStateName::Stopping), false) => Ok(Submitted::new(id, None)),
            (Some(InstanceStateName::Stopped), true) => {
                let response = self.client.start_instances().instance_ids(id).send().await.map_err(write_error("start the EC2 instance"))?;
                Ok(Operation::submitted(&response, id, ownership, Effect::Power(true)))
            }
            (Some(InstanceStateName::Running), false) => {
                require_ebs_boot(&current)?;
                let response = self.client.stop_instances().instance_ids(id).send().await.map_err(write_error("stop the EC2 instance"))?;
                Ok(Operation::submitted(&response, id, ownership, Effect::Power(false)))
            }
            _ => Err(ProviderError::sdk(Provider::Aws, "change the EC2 instance's power state")(format!("{id} is {}", state_label(state)))),
        }
    }

    async fn resize(&self, (id, ownership): (&str, Uuid)) -> Result<Submitted, ProviderError> {
        let current = self.owned(id, ownership).await?;
        let kind = current.instance_type().map(InstanceType::as_str);
        let state = current.state().and_then(|state| state.name());
        reject_terminal(id, state, "resize the EC2 instance")?;
        match state {
            _ if kind.is_some_and(|actual| actual.eq_ignore_ascii_case(&self.instance_type)) => Ok(Submitted::new(id, None)),
            Some(InstanceStateName::Stopped) if current.root_device_type() == Some(&DeviceType::Ebs) => {
                let response = self
                    .client
                    .modify_instance_attribute()
                    .instance_id(id)
                    .instance_type(AttributeValue::builder().value(&self.instance_type).build())
                    .send()
                    .await
                    .map_err(write_error("resize the stopped EC2 instance"))?;
                Ok(Operation::submitted(&response, id, ownership, Effect::Resize(self.instance_type.clone())))
            }
            _ => Err(ProviderError::sdk(Provider::Aws, "resize the EC2 instance")(format!("{id} needs an EBS-backed boot disk and stopped state, found {}", state_label(state)))),
        }
    }

    async fn retain_disks(&self, (id, ownership): (&str, Uuid), disks: DiskRetention) -> Result<Submitted, ProviderError> {
        let Some(current) = find(&self.client, id).await? else { return Ok(Submitted::new(id, None)) };
        require_zone(self.zone.as_deref(), &current)?;
        match current.state().and_then(|state| state.name()) {
            Some(InstanceStateName::Terminated) => Ok(Submitted::new(id, None)),
            Some(InstanceStateName::ShuttingDown) => require_owner(&current, id, ownership).map(|()| Submitted::new(id, None)),
            _ => {
                require_owner(&current, id, ownership)?;
                require_ebs_boot(&current)?;
                set_retention(&self.client, &current, ownership, disks)
                    .await
                    .map(|changed| changed.map_or_else(|| Submitted::new(id, None), |response| Operation::submitted(&response, id, ownership, Effect::DiskRetention(disks))))
            }
        }
    }

    pub(crate) async fn delete(&self, machine: MachineIdentity<'_>, disks: DiskRetention, _request: Uuid) -> Result<Submitted, ProviderError> {
        let (id, ownership) = recorded(machine)?;
        let Some(current) = find(&self.client, id).await? else { return Ok(Submitted::new(id, None)) };
        require_zone(self.zone.as_deref(), &current)?;
        let state = current.state().and_then(|state| state.name());
        match state {
            Some(InstanceStateName::Terminated) => Ok(Submitted::new(id, None)),
            Some(InstanceStateName::ShuttingDown) => require_owner(&current, id, ownership).map(|()| Submitted::new(id, None)),
            Some(InstanceStateName::Stopped) => {
                require_owner(&current, id, ownership)?;
                require_ebs_boot(&current)?;
                confirm_retention(&self.client, &current, ownership, disks).await?;
                let response = self.client.terminate_instances().instance_ids(id).send().await.map_err(write_error("terminate the stopped EC2 instance"))?;
                Ok(Operation::submitted(&response, id, ownership, Effect::Delete))
            }
            _ => Err(ProviderError::sdk(Provider::Aws, "terminate the EC2 instance")(format!("{id} must be stopped, found {}", state_label(state)))),
        }
    }

    pub(crate) async fn is_deleted(&self, machine: MachineIdentity<'_>) -> Result<bool, ProviderError> {
        let (id, ownership) = recorded(machine)?;
        match find(&self.client, id).await? {
            None => Ok(true),
            Some(instance) => {
                require_zone(self.zone.as_deref(), &instance)?;
                match instance.state().and_then(|state| state.name()) {
                    Some(InstanceStateName::Terminated) => Ok(true),
                    _ => require_owner(&instance, id, ownership).map(|()| false),
                }
            }
        }
    }

    pub(crate) async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.is_finished(operation).await.map(Progress::from) }

    async fn is_finished(&self, operation: &Operation) -> Result<bool, ProviderError> {
        let Operation { machine: id, owner: ownership, effect, .. } = operation;
        if *effect == Effect::Delete {
            return self.is_deleted(MachineIdentity { id, immutable: id, owner: Some(*ownership) }).await;
        }
        let held = existing(&self.client, id).await?;
        require_zone(self.zone.as_deref(), &held)?;
        let state = held.state().and_then(|state| state.name());
        match effect {
            Effect::Adopt => match owner(&held).and_then(Tag::value) {
                None => reject_terminal(id, state, "confirm EC2 instance adoption").map(|()| false),
                Some(_) => require_owner(&held, id, *ownership).map(|()| true),
            },
            changed => {
                require_owner(&held, id, *ownership)?;
                reject_terminal(id, state, "confirm the EC2 instance change")?;
                Ok(match changed {
                    Effect::Power(true) => state == Some(&InstanceStateName::Running),
                    Effect::Power(false) => state == Some(&InstanceStateName::Stopped),
                    Effect::Resize(size) => held.instance_type().is_some_and(|kind| kind.as_str().eq_ignore_ascii_case(size)),
                    Effect::DiskRetention(disks) => has_retention(&held, *disks),
                    Effect::Adopt | Effect::Delete => false,
                })
            }
        }
    }

    async fn owned(&self, id: &str, ownership: Uuid) -> Result<Instance, ProviderError> {
        let instance = existing(&self.client, id).await?;
        require_zone(self.zone.as_deref(), &instance)?;
        require_owner(&instance, id, ownership)?;
        Ok(instance)
    }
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Creation {
    pub id: String,
    pub reservation: Option<String>,
    pub request: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operation {
    machine: String,
    owner: Uuid,
    request: Option<String>,
    effect: Effect,
}

impl Operation {
    fn submitted(response: &impl RequestId, id: &str, owner: Uuid, effect: Effect) -> Submitted {
        Submitted::new(id, Some(resource::Operation::Ec2Instance(Self { machine: id.to_owned(), owner, request: response.request_id().map(str::to_owned), effect })))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Effect {
    Adopt,
    Power(bool),
    Resize(String),
    DiskRetention(DiskRetention),
    Delete,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [INSTANCES]

pub(crate) async fn find(client: &Client, id: &str) -> Result<Option<Instance>, ProviderError> {
    let error = read_error("describe the EC2 instance");
    match client.describe_instances().instance_ids(id).send().await {
        Ok(response) => {
            let found = response.reservations.into_iter().flatten().flat_map(|reservation| reservation.instances.into_iter().flatten());
            found
                .exactly_one()
                .ok()
                .filter(|instance| instance.instance_id() == Some(id))
                .map(Some)
                .ok_or_else(|| ProviderError::sdk(Provider::Aws, "identify the EC2 instance")(format!("no single instance matches {id} in the successful response")))
        }
        Err(source) if source.as_service_error().and_then(ProvideErrorMetadata::code) == Some("InvalidInstanceID.NotFound") => Ok(None),
        Err(source) => Err(error(source)),
    }
}

pub(crate) async fn existing(client: &Client, id: &str) -> Result<Instance, ProviderError> {
    find(client, id).await?.ok_or_else(|| ProviderError::configuration(Provider::Aws, id, "the instance does not exist"))
}

fn require_zone<'instance>(zone: Option<&str>, instance: &'instance Instance) -> Result<Option<&'instance str>, ProviderError> {
    let placement = instance.placement();
    let zone_id = placement.and_then(Placement::availability_zone_id);
    let zone_name = placement.and_then(Placement::availability_zone);
    match zone {
        Some(wanted) if zone_id != Some(wanted) && zone_name != Some(wanted) => Err(ProviderError::sdk(Provider::Aws, "match the EC2 instance's Availability Zone")(format!(
            "{} is in {}, expected {wanted}",
            instance.instance_id().unwrap_or("the returned instance"),
            zone_id.or(zone_name).unwrap_or("an unreported zone")
        ))),
        _ => Ok(zone_id.or(zone_name)),
    }
}

pub(crate) async fn machine_for(client: &Client, zone: Option<&str>, target: MachineIdentity<'_>) -> Result<Instance, ProviderError> {
    let error = ProviderError::sdk(Provider::Aws, "identify the EC2 instance to change");
    (target.id == target.immutable).ok_or_else(|| error("the instance no longer matches the recorded ID".to_owned()))?;
    let found = existing(client, target.id).await?;
    require_zone(zone, &found)?;
    let recorded = target.owner.map(|id| id.to_string());
    (owner(&found).and_then(Tag::value) == recorded.as_deref()).then_some(found).ok_or_else(|| error(format!("{} has another owner", target.id)))
}

pub(crate) fn is_ready<T>(id: &str, found: &Found<T>, owner: Uuid) -> Result<bool, ProviderError> {
    match found.owner {
        Some(actual) if actual != owner => Err(ProviderError::sdk(Provider::Aws, "observe the EC2 operation")(format!("{id} does not belong to {owner}"))),
        Some(_) => Ok(found.ready),
        None => Ok(false),
    }
}

fn recorded(machine: MachineIdentity<'_>) -> Result<(&str, Uuid), ProviderError> {
    (machine.id == machine.immutable).ok_or_else(|| ProviderError::configuration(Provider::Aws, machine.id, "the recorded instance ID differs from the target"))?;
    machine.owner(Provider::Aws).map(|owner| (machine.id, owner))
}

pub(crate) fn owner(current: &Instance) -> Option<&Tag> { current.tags().iter().find(|tag| tag.key() == Some(OWNER_TAG)) }

fn require_owner(instance: &Instance, id: &str, ownership: Uuid) -> Result<(), ProviderError> {
    (owner(instance).and_then(Tag::value) == Some(ownership.to_string().as_str()))
        .ok_or_else(|| ProviderError::sdk(Provider::Aws, "observe EC2 instance ownership")(format!("{id} does not belong to {ownership}")))
}

fn require_ebs_boot(instance: &Instance) -> Result<(), ProviderError> {
    (instance.root_device_type() == Some(&DeviceType::Ebs)).ok_or_else(|| ProviderError::sdk(Provider::Aws, "preserve the EC2 boot storage")("the instance has no reported EBS boot volume"))
}

fn reject_terminal(id: &str, state: Option<&InstanceStateName>, operation: &'static str) -> Result<(), ProviderError> {
    match state {
        Some(terminal @ (InstanceStateName::ShuttingDown | InstanceStateName::Terminated)) => Err(ProviderError::sdk(Provider::Aws, operation)(format!("{id} is {}", terminal.as_str()))),
        _ => Ok(()),
    }
}

fn state_label(state: Option<&InstanceStateName>) -> &str { state.map_or("an unreported state", InstanceStateName::as_str) }

// --- [DISK_RETENTION]

async fn set_retention(client: &Client, instance: &Instance, owner: Uuid, disks: DiskRetention) -> Result<Option<ModifyInstanceAttributeOutput>, ProviderError> {
    let error = ProviderError::sdk(Provider::Aws, "change the EBS volume's termination policy");
    let id = instance.instance_id().ok_or_else(|| error("the instance ID is absent".to_owned()))?;
    check_retention(client, instance, id, owner, disks).await?;
    let delete = disks == DiskRetention::Delete;
    let updates = instance
        .block_device_mappings()
        .iter()
        .filter(|mapping| mapping.ebs().and_then(EbsInstanceBlockDevice::delete_on_termination) != Some(delete))
        .map(|mapping| {
            InstanceBlockDeviceMappingSpecification::builder()
                .set_device_name(mapping.device_name().map(str::to_owned))
                .ebs(EbsInstanceBlockDeviceSpecification::builder().delete_on_termination(delete).build())
                .build()
        })
        .collect::<Vec<_>>();
    if updates.is_empty() {
        Ok(None)
    } else {
        client.modify_instance_attribute().instance_id(id).set_block_device_mappings(Some(updates)).send().await.map(Some).map_err(write_error("change the EBS volumes' termination policy"))
    }
}

fn has_retention(instance: &Instance, disks: DiskRetention) -> bool {
    let delete = disks == DiskRetention::Delete;
    !instance.block_device_mappings().is_empty() && instance.block_device_mappings().iter().all(|mapping| mapping.ebs().and_then(EbsInstanceBlockDevice::delete_on_termination) == Some(delete))
}

async fn confirm_retention(client: &Client, instance: &Instance, owner: Uuid, disks: DiskRetention) -> Result<(), ProviderError> {
    let error = ProviderError::sdk(Provider::Aws, "confirm the EBS volumes' termination policy");
    let id = instance.instance_id().ok_or_else(|| error("the instance ID is absent".to_owned()))?;
    has_retention(instance, disks).ok_or_else(|| error(format!("{id} does not yet report the requested {disks:?} disk policy")))?;
    check_retention(client, instance, id, owner, disks).await
}

async fn check_retention(client: &Client, instance: &Instance, id: &str, owner: Uuid, disks: DiskRetention) -> Result<(), ProviderError> {
    let error = ProviderError::sdk(Provider::Aws, "identify the EBS volumes affected by termination");
    let volumes = instance
        .block_device_mappings()
        .iter()
        .map(|mapping| mapping.device_name().and_then(|_| mapping.ebs()?.volume_id()).ok_or_else(|| error(format!("{id} has an unreported volume mapping"))))
        .collect::<Result<Vec<_>, _>>()?;
    (!volumes.is_empty()).ok_or_else(|| error(format!("{id} reported no block device mappings")))?;
    if disks == DiskRetention::Delete {
        let owner = owner.to_string();
        future::join_all(volumes.into_iter().map(async |volume| {
            let held = disks::aws::find(client, volume).await?;
            let exclusive = held.as_ref().is_some_and(|disk| {
                disks::aws::owner(disk) == Some(owner.as_str()) && disks::aws::active_attachments(disk).at_most_one().ok().flatten().is_some_and(|attachment| attachment.instance_id() == Some(id))
            });
            exclusive.ok_or_else(|| error(format!("{volume} is missing, shared, or belongs to a different allocation")))
        }))
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    }
    Ok(())
}

// --- [OWNERS]

pub(crate) fn owner_tags(resource: ResourceType, identity: Uuid) -> TagSpecification {
    TagSpecification::builder().resource_type(resource).tags(Tag::builder().key(OWNER_TAG).value(identity.to_string()).build()).build()
}

pub(crate) fn tagged_owner(tags: &[Tag]) -> Option<Uuid> { tags.iter().find_map(|tag| (tag.key() == Some(OWNER_TAG)).then(|| tag.value()?.parse().ok()).flatten()) }

pub(crate) fn owner_filter(identity: Uuid) -> Filter { attribute(&format!("tag:{OWNER_TAG}"), &identity.to_string()) }

pub(crate) fn attribute(name: &str, value: &str) -> Filter { Filter::builder().name(name).values(value).build() }

pub(crate) fn unique<T>(found: impl IntoIterator<Item = T>, identity: &str, operation: &'static str) -> Result<Option<T>, ProviderError> {
    found.into_iter().at_most_one().map_err(|_| ProviderError::sdk(Provider::Aws, operation)(format!("more than one resource has identity {identity}")))
}

pub(crate) fn without_retry() -> Builder { Builder::new().retry_config(RetryConfig::disabled()) }
