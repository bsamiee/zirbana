use core::{net::IpAddr, num::NonZero, time::Duration};

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{
    self, AttributeValue, BlockDeviceMapping, DeviceType, EbsBlockDevice, EbsInstanceBlockDeviceSpecification, HttpTokensState, InstanceBlockDeviceMappingSpecification, InstanceLifecycleType,
    InstanceMetadataOptionsRequest, InstanceNetworkInterfaceSpecification, InstanceStateName, Placement, ResourceType, SpotInstanceRequest, SpotInstanceState, SpotInstanceType, TagSpecification,
    VolumeType,
};
use aws_smithy_types::base64;
use itertools::{Either, Itertools};
use uuid::Uuid;
use zirbana_accounts::aws::{Account, read_error, write_error};
use zirbana_accounts::ec2::{Regional, filter, made, owner_tags, tag};
use zirbana_accounts::{Kind, Location, MutationBatch, Natives, Observation, Operation, Owner, Provider, ProviderError, Refusal, Replay, Scope, Submission};

use super::{Change, DiskRetention, Machine, MachineDisk, NetworkInterface, Power, PowerState, Removal, Request};
use crate::disks::{DiskKind, check_exclusive, owned_disks};
use crate::hardware::{Hardware, architecture};
use crate::offers;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Aws;

pub(crate) const TOKEN: Replay = Replay::Token { valid: Duration::from_hours(12) };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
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
impl Kind<Account> for Machine {
    type Native = Regional<types::Instance>;

    const ENDPOINT: &'static str = "instance-id";
    const REPLAY: Replay = TOKEN;

    async fn observe(account: &Account, native: Regional<types::Instance>) -> Result<Observation<Self>, ProviderError> {
        let instance = &native.native;
        let missing = || ProviderError::incomplete(PROVIDER, instance.instance_id().unwrap_or("an EC2 instance"));
        let state = instance.state().and_then(|state| state.name()).ok_or_else(missing)?;
        let power = match state {
            InstanceStateName::Pending => PowerState::Starting,
            InstanceStateName::Running => PowerState::Running,
            InstanceStateName::Stopping => PowerState::Stopping,
            InstanceStateName::Stopped => PowerState::Stopped,
            InstanceStateName::ShuttingDown => PowerState::Deleting,
            InstanceStateName::Terminated => PowerState::Deleted,
            _ => PowerState::Unknown,
        };
        let size = instance.instance_type().ok_or_else(missing)?.as_str().to_owned();
        let ephemeral = (instance.root_device_type() == Some(&DeviceType::InstanceStore)).then_some(MachineDisk { retention: DiskRetention::Delete, boot: true, .. });
        let disks = instance.block_device_mappings().iter().filter_map(|mapping| {
            let volume = mapping.ebs()?;
            Some(MachineDisk {
                id: volume.volume_id().map(str::to_owned),
                interface: mapping.device_name().map(str::to_owned),
                retention: if volume.delete_on_termination() == Some(true) { DiskRetention::Delete } else { DiskRetention::Retain },
                boot: mapping.device_name() == instance.root_device_name(),
            })
        });
        let interfaces = instance.network_interfaces().iter().filter_map(|interface| {
            let primary = interface.attachment().is_some_and(|attachment| attachment.device_index() == Some(0) && attachment.network_card_index().unwrap_or_default() == 0);
            Some(NetworkInterface { id: interface.network_interface_id()?.to_owned(), primary })
        });
        let specification = offers::aws::instance_type(account, &native.region, &size).await;
        let ephemeral_data = specification.as_ref().ok().and_then(Option::as_ref).and_then(types::InstanceTypeInfo::instance_storage_supported) != Some(false);
        let specification = specification.as_ref().map_or_else(Hardware::unknown, |found| found.as_ref().map_or_else(Hardware::default, offers::aws::hardware));
        let vcpus = instance.cpu_options().and_then(|options| u32::try_from(options.core_count()?.checked_mul(options.threads_per_core()?)?).ok()).filter(|&cpus| cpus > 0);
        let architectures = instance.architecture().map_or(specification.architectures, |arch| vec![architecture(arch.as_str())]);
        let (public, private) = addresses(instance)?;
        let is_unstoppable = ephemeral.is_some() || instance.instance_lifecycle() == Some(&InstanceLifecycleType::Spot);
        let observed = Self {
            state: state.as_str().to_owned(),
            power,
            size: Some(size),
            hardware: Hardware { vcpus: vcpus.or(specification.vcpus), architectures, ..specification },
            disks: ephemeral.into_iter().chain(disks).collect(),
            ephemeral_data,
            interfaces: interfaces.collect(),
            public,
            private,
            removal: if is_unstoppable { Removal::Running } else { Removal::Stopped },
            ..
        };
        let found = native.observation(power.is_settled(), observed)?;
        Ok(Observation {
            location: Location { zone: instance.placement().and_then(|placement| account.zone([placement.availability_zone_id(), placement.availability_zone()])), ..found.location },
            failure: (power == PowerState::Deleted).then(|| instance.state_reason().and_then(|reason| reason.message()).unwrap_or("the instance was terminated").to_owned()),
            ..found
        })
    }

    async fn create(account: &Account, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let launch = request.launch::<Launch>(PROVIDER)?;
        let subnet = request.resolve_network_reference(PROVIDER, launch.subnet.as_deref(), |network| &network.subnet)?;
        let subnet = subnet.ok_or_else(|| PROVIDER.refuse(request.name, "an instance needs a subnet or a prepared network"))?;
        let interface = InstanceNetworkInterfaceSpecification::builder()
            .device_index(0)
            .subnet_id(subnet)
            .set_associate_public_ip_address(launch.public_ip)
            .set_groups(Some(launch.security_groups.clone()))
            .delete_on_termination(true)
            .build();
        let (size, (zone, zone_id), (kind, iops, throughput)) = (request.size.name(PROVIDER)?, zone(account), performance(request.boot.kind));
        let boot = EbsBlockDevice::builder()
            .encrypted(true)
            .set_volume_size(request.boot.bytes.map(|bytes| PROVIDER.gibibytes(bytes)).transpose()?)
            .volume_type(kind)
            .set_iops(iops)
            .set_throughput(throughput)
            .delete_on_termination(false)
            .build();
        let images = Client::new(account.config()).describe_images().image_ids(&launch.image).send().await.map_err(read_error("read the EC2 boot image"))?;
        let root = images.images().first().and_then(|image| image.root_device_name()).ok_or_else(|| PROVIDER.refuse(&launch.image, "the image names no root device"))?;
        let launched = account
            .writer(account.location())
            .run_instances()
            .client_token(owner)
            .image_id(&launch.image)
            .instance_type(size.into())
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
            .user_data(base64::encode(request.user_data(&launch.user)))
            .send()
            .await
            .map_err(write_error("launch the EC2 instance"))?;
        made(launched.instances.into_iter().flatten().next().and_then(|instance| instance.instance_id), owner)
    }

    async fn mark(account: &Account, found: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let marked = owned_disks(account, found).await?.into_iter().map(|disk| disk.identity.id).chain([found.identity.id.clone()]).collect();
        let call = account.writer(&found.location).create_tags().set_resources(Some(marked)).tags(tag(Owner::KEY, owner));
        call.send().await.map(|_| None).map_err(write_error("tag the EC2 instance and its volumes with their owner"))
    }

    async fn apply(account: &Account, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (id, client) = (&found.identity.id, account.writer(&found.location));
        match change {
            Change::Power(Power::On) => client.start_instances().instance_ids(id).send().await.map(drop).map_err(write_error("start the EC2 instance")),
            Change::Power(stop) => {
                let is_cut = *stop == Power::Cut;
                client.stop_instances().instance_ids(id).force(is_cut).skip_os_shutdown(is_cut).send().await.map(drop).map_err(write_error("stop the EC2 instance"))
            }
            Change::Resize(size) => {
                let size = AttributeValue::builder().value(size.name(PROVIDER)?).build();
                client.modify_instance_attribute().instance_id(id).instance_type(size).send().await.map(drop).map_err(write_error("resize the EC2 instance"))
            }
            Change::Retain(disposition) => {
                let changed = found.observed.disks.iter().filter(|disk| disk.retention != disposition.for_disk(disk)).map(|disk| {
                    let device = disk.interface.clone().ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("the provider deletes its boot storage with it")))?;
                    let ebs = EbsInstanceBlockDeviceSpecification::builder().delete_on_termination(disposition.for_disk(disk) == DiskRetention::Delete).build();
                    Ok(InstanceBlockDeviceMappingSpecification::builder().device_name(device).ebs(ebs).build())
                });
                let changed = changed.collect::<Result<Vec<_>, ProviderError>>()?;
                check_exclusive(account, found, Some(*disposition)).await?;
                let call = client.modify_instance_attribute().instance_id(id).set_block_device_mappings(Some(changed));
                call.send().await.map(drop).map_err(write_error("change the EBS volumes' termination policy"))
            }
        }
        .map(|()| None)
    }

    async fn check_removal(account: &Account, found: &Observation<Self>) -> Result<(), ProviderError> { check_exclusive(account, found, None).await }

    async fn delete(account: &Account, found: &Observation<Self>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let renewing = match found.observed.removal {
            Removal::Running => persistent_spot_requests(account, found).await?,
            Removal::Stopped | Removal::TermEnd => Vec::new(),
        };
        let cancelled = MutationBatch::default().then(renewing.into_iter().map(|request| cancel_spot_request(account, &found.location, request))).await?;
        cancelled.then([Natives::<Regional<types::Instance>>::erase(account, <Self as Kind<Account>>::ENDPOINT, found, request)]).await.map(|sent| sent.operation)
    }
}

async fn persistent_spot_requests(account: &Account, found: &Observation<Machine>) -> Result<Vec<String>, ProviderError> {
    let read = Client::new(&account.at(&found.location)).describe_spot_instance_requests().filters(filter("instance-id", &found.identity.id)).send().await;
    let requests = read.map_err(read_error("read the Spot request of the instance"))?.spot_instance_requests.unwrap_or_default();
    let is_open = |request: &SpotInstanceRequest| matches!(request.state(), Some(SpotInstanceState::Open | SpotInstanceState::Active | SpotInstanceState::Disabled));
    let renewing = requests.into_iter().filter(|request| is_open(request) && request.r#type() == Some(&SpotInstanceType::Persistent));
    Ok(renewing.filter_map(|request| request.spot_instance_request_id).collect())
}

async fn cancel_spot_request(account: &Account, location: &Location, request: String) -> Result<Option<Operation>, ProviderError> {
    let call = account.writer(location).cancel_spot_instance_requests().spot_instance_request_ids(request);
    call.send().await.map(|_| None).map_err(write_error("cancel the Spot request, which launches another instance for a terminated one"))
}

pub(crate) fn zone(account: &Account) -> (Option<String>, Option<String>) {
    match account.location().zone.clone() {
        Some(name) if account.region().is_ok_and(|region| name.starts_with(region)) => (Some(name), None),
        id => (None, id),
    }
}

pub(crate) fn performance(kind: Option<&DiskKind>) -> (VolumeType, Option<i32>, Option<i32>) {
    let count = |rate: NonZero<u32>| rate.get().try_into().unwrap_or(i32::MAX);
    (kind.map_or(VolumeType::Gp3, |kind| kind.name.as_str().into()), kind.and_then(|kind| kind.iops).map(count), kind.and_then(|kind| kind.throughput).map(count))
}

fn addresses(instance: &types::Instance) -> Result<(Vec<IpAddr>, Vec<IpAddr>), ProviderError> {
    let held = instance.network_interfaces().iter().flat_map(|interface| {
        let ipv4 = interface.private_ip_addresses().iter();
        let ipv4 = ipv4.flat_map(|ip| [(Some(true), ip.association().and_then(|held| held.public_ip())), (Some(false), ip.private_ip_address())]);
        ipv4.chain(interface.ipv6_addresses().iter().map(|ip| (None, ip.ipv6_address())))
    });
    let held = held.filter_map(|(is_public, ip)| Some(ip?.parse::<IpAddr>().map(|ip| if is_public.unwrap_or_else(|| ip.is_global()) { Either::Left(ip) } else { Either::Right(ip) })));
    held.process_results(|parsed| parsed.partition_map(|ip| ip)).map_err(ProviderError::sdk(PROVIDER, "decode an EC2 address"))
}
