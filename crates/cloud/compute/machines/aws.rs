use core::{net::IpAddr, num::NonZero, time::Duration};

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::error::ProvideErrorMetadata;
use aws_sdk_ec2::types::{
    self, AttributeValue, BlockDeviceMapping, DeviceType, EbsBlockDevice, EbsInstanceBlockDeviceSpecification, EbsStatusDetails, EventCode, HttpTokensState, InstanceBlockDeviceMappingSpecification,
    InstanceLifecycleType, InstanceMetadataOptionsRequest, InstanceNetworkInterfaceSpecification, InstanceStateName, InstanceStatusDetails, InstanceStatusEvent, InstanceStatusSummary,
    InstanceTypeInfo, PerformanceStatusSummary, Placement, ResourceType, SpotInstanceRequest, SpotInstanceState, SpotInstanceType, StateReason, SummaryStatus, Tag, TagSpecification, VolumeType,
};
use aws_smithy_types::{DateTime, base64};
use aws_smithy_types_convert::date_time::DateTimeExt;
use itertools::{Either, Itertools};
use jiff::Timestamp;
use uuid::Uuid;
use zirbana_accounts::aws::ec2::{Regional, filter, made, owner_tags, tag};
use zirbana_accounts::aws::{Account, AvailabilityZone, read_error, write_error};
use zirbana_accounts::{Guarantees, Idempotency, Kind, Location, MutationBatch, Natives, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Submission};

use super::{AttachedDisks, Change, DiskRetention, Lifecycle, LocalStorage, Machine, MachineDisk, NetworkInterface, Power, PowerState, Recovery, Request};
use crate::hardware::{self, DiskKind, Hardware, architecture};
use crate::health::{Event, EventKind, Health, Monitor, Report};
use crate::logins::Logins;
use crate::orders::Orders;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Aws;

const SCALING_GROUP: &str = "aws:autoscaling:groupName";

pub(crate) const TOKEN: Idempotency = Idempotency::Token { valid: Duration::from_hours(12) };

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
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: TOKEN };

    async fn observe(account: &Account, regional: Regional<types::Instance>) -> Result<Observation<Self>, ProviderError> {
        let instance = &regional.native;
        let missing = || ProviderError::incomplete(PROVIDER, instance.instance_id().unwrap_or("an EC2 instance"));
        let state = instance.state().and_then(|state| state.name()).ok_or_else(missing)?;
        let power = match state {
            InstanceStateName::Pending => PowerState::Starting,
            InstanceStateName::Running => PowerState::Running,
            InstanceStateName::Stopping => PowerState::Stopping,
            InstanceStateName::Stopped if instance.state_reason().and_then(StateReason::code) == Some("Client.UserInitiatedHibernate") => PowerState::Suspended,
            InstanceStateName::Stopped => PowerState::Stopped,
            InstanceStateName::ShuttingDown => PowerState::Deleting,
            InstanceStateName::Terminated => PowerState::Deleted,
            _ => PowerState::Unknown,
        };
        let size = instance.instance_type().ok_or_else(missing)?.as_str().to_owned();
        let instance_store = (instance.root_device_type() == Some(&DeviceType::InstanceStore)).then_some(MachineDisk { retention: DiskRetention::Delete, boot: true, .. });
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
        let specification = hardware::aws::instance_type(account, &regional.region, &size).await;
        let has_local_disks = specification.as_ref().ok().and_then(Option::as_ref).and_then(InstanceTypeInfo::instance_storage_supported) != Some(false);
        let specification = specification.as_ref().map_or_else(Hardware::unknown, |listed| listed.as_ref().map_or_else(Hardware::default, hardware::aws::hardware));
        let vcpus = instance.cpu_options().and_then(|options| u32::try_from(options.core_count()?.checked_mul(options.threads_per_core()?)?).ok()).filter(|&cpus| cpus > 0);
        let architectures = instance.architecture().map_or(specification.architectures, |arch| vec![architecture(arch.as_str())]);
        let (public, private) = addresses(instance)?;
        let is_spot = instance.instance_lifecycle() == Some(&InstanceLifecycleType::Spot);
        let is_ephemeral = instance_store.is_some() || is_spot;
        let is_interrupted = is_spot && *state == InstanceStateName::Stopped && instance.state_reason().and_then(StateReason::code).is_none_or(|code| !code.starts_with("Client."));
        let group = instance.tags().iter().find(|tag| tag.key() == Some(SCALING_GROUP)).and_then(Tag::value);
        let local = if has_local_disks { LocalStorage::Data } else { LocalStorage::None };
        let machine = Self {
            state: state.as_str().to_owned(),
            power,
            lifecycle: if is_ephemeral { Lifecycle::Ephemeral } else { Lifecycle::Persistent { local } },
            recovery: group.map(|group| Recovery::Group(group.to_owned())).or(is_interrupted.then_some(Recovery::Capacity)),
            size: Some(size),
            hardware: Hardware { vcpus: vcpus.or(specification.vcpus), architectures, ..specification },
            disks: instance_store.into_iter().chain(disks).collect(),
            interfaces: interfaces.collect(),
            public,
            private,
            ..
        };
        let observation = regional.observation(power.is_settled(), machine)?;
        Ok(Observation {
            location: Location {
                zone: instance.placement().and_then(|placement| account.zone(AvailabilityZone { id: placement.availability_zone_id(), name: placement.availability_zone() })),
                ..observation.location
            },
            failure: (power == PowerState::Deleted).then(|| instance.state_reason().and_then(StateReason::message).unwrap_or("the instance was terminated").to_owned()),
            ..observation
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
        let (size, (kind, iops, throughput)) = (request.size.name(PROVIDER)?, performance(request.boot.kind));
        let zone = account.zone_reference(account.location().zone.as_deref());
        let boot = EbsBlockDevice::builder()
            .encrypted(true)
            .set_volume_size(request.boot.bytes.map(|bytes| PROVIDER.gibibytes(bytes)).transpose()?)
            .volume_type(kind)
            .set_iops(iops)
            .set_throughput(throughput)
            .delete_on_termination(false)
            .build();
        let image = hardware::aws::boot_image(account, &launch.image).await?;
        let root = image.root_device_name().ok_or_else(|| PROVIDER.refuse(&launch.image, "the image names no root device"))?;
        let launched = account
            .writer(account.location())
            .run_instances()
            .client_token(owner)
            .image_id(&launch.image)
            .instance_type(size.into())
            .min_count(1)
            .max_count(1)
            .network_interfaces(interface)
            .placement(Placement::builder().set_availability_zone(zone.name).set_availability_zone_id(zone.id).build())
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

    async fn mark(account: &Account, machine: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let resources = account.owned_disks(machine).await?.into_iter().map(|disk| disk.identity.id).chain([machine.identity.id.clone()]).collect();
        let call = account.writer(&machine.location).create_tags().set_resources(Some(resources)).tags(tag(Owner::KEY, owner));
        call.send().await.map(|_| None).map_err(write_error("tag the EC2 instance and its volumes with their owner"))
    }

    async fn apply(account: &Account, machine: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (id, client) = (&machine.identity.id, account.writer(&machine.location));
        match (change, machine.observed.power) {
            (Change::Power(Power::On), _) | (Change::Power(Power::Off), PowerState::Suspended) =>
                client.start_instances().instance_ids(id).send().await.map(|_| None).map_err(write_error("start the EC2 instance")),
            (Change::Power(stop), _) => {
                let is_cut = *stop == Power::Cut;
                let call = client.stop_instances().instance_ids(id).skip_os_shutdown(is_cut).force(is_cut);
                call.send().await.map(|_| None).map_err(|error| match error.code() {
                    Some("IncorrectInstanceState") => PROVIDER.refuse(id, Refusal::State("EC2 stops an instance once it has started")),
                    _ => write_error("stop the EC2 instance")(error),
                })
            }
            (Change::Resize(size), _) => {
                let size = AttributeValue::builder().value(size.name(PROVIDER)?).build();
                client.modify_instance_attribute().instance_id(id).instance_type(size).send().await.map(|_| None).map_err(write_error("resize the EC2 instance"))
            }
            (Change::Retain(disposition), _) => {
                let changed = machine.observed.disks.iter().filter(|disk| disk.retention != disposition.for_disk(disk)).map(|disk| {
                    let device = disk.interface.clone().ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("the provider deletes its boot storage with it")))?;
                    let ebs = EbsInstanceBlockDeviceSpecification::builder().delete_on_termination(disposition.for_disk(disk) == DiskRetention::Delete).build();
                    Ok(InstanceBlockDeviceMappingSpecification::builder().device_name(device).ebs(ebs).build())
                });
                let changed = changed.collect::<Result<Vec<_>, ProviderError>>()?;
                account.check_exclusive(machine, Some(*disposition)).await?;
                let call = client.modify_instance_attribute().instance_id(id).set_block_device_mappings(Some(changed));
                call.send().await.map(|_| None).map_err(write_error("change the EBS volumes' termination policy"))
            }
        }
    }

    async fn check_removal(account: &Account, machine: &Observation<Self>) -> Result<(), ProviderError> { account.check_exclusive(machine, None).await }

    async fn delete(account: &Account, machine: &Observation<Self>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let renewing = match machine.observed.lifecycle {
            Lifecycle::Ephemeral => persistent_spot_requests(account, machine).await?,
            Lifecycle::Persistent { .. } | Lifecycle::Prepaid => Vec::new(),
        };
        let cancelled = MutationBatch::default().then(renewing.into_iter().map(|request| cancel_spot_request(account, &machine.location, request))).await?;
        cancelled.then([Natives::<Regional<types::Instance>>::erase(account, <Self as Kind<Account>>::ENDPOINT, machine, request)]).await.map(|sent| sent.operation)
    }
}

impl Logins<Machine> for Account {}

impl Orders<Machine> for Account {}

// --- [SPOT_REQUESTS]

async fn persistent_spot_requests(account: &Account, machine: &Observation<Machine>) -> Result<Vec<String>, ProviderError> {
    let answer = Client::new(&account.at(&machine.location)).describe_spot_instance_requests().filters(filter("instance-id", &machine.identity.id)).send().await;
    let requests = answer.map_err(read_error("read the Spot request of the instance"))?.spot_instance_requests.unwrap_or_default();
    let is_open = |request: &SpotInstanceRequest| matches!(request.state(), Some(SpotInstanceState::Open | SpotInstanceState::Active | SpotInstanceState::Disabled));
    let renewing = requests.into_iter().filter(|request| is_open(request) && request.r#type() == Some(&SpotInstanceType::Persistent));
    Ok(renewing.filter_map(|request| request.spot_instance_request_id).collect())
}

async fn cancel_spot_request(account: &Account, location: &Location, request: String) -> Result<Option<Operation>, ProviderError> {
    let call = account.writer(location).cancel_spot_instance_requests().spot_instance_request_ids(request);
    call.send().await.map(|_| None).map_err(write_error("cancel the Spot request, which launches another instance for a terminated one"))
}

// --- [HEALTH]

#[async_trait]
impl Monitor<Machine> for Account {
    async fn health(&self, machine: &Observation<Machine>) -> Result<Report, ProviderError> {
        let id = &machine.identity.id;
        let answer = Client::new(&self.at(&machine.location)).describe_instance_status().instance_ids(id).include_all_instances(true).send().await;
        let statuses = answer.map_err(read_error("read the status checks of the EC2 instance"))?.instance_statuses.unwrap_or_default();
        let status = statuses.first().ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
        let checked = |summary: Option<&InstanceStatusSummary>| summary.map_or_default(|summary| health(summary.status(), summary.details().iter().filter_map(InstanceStatusDetails::impaired_since)));
        Ok(Report {
            host: checked(status.system_status()),
            guest: checked(status.instance_status()),
            disks: status.attached_ebs_status().map_or_default(|summary| health(summary.status(), summary.details().iter().filter_map(EbsStatusDetails::impaired_since))),
            events: Some(status.events().iter().filter(|event| !is_over(event)).map(scheduled).chain(status.performance_status().and_then(degradation)).collect()),
        })
    }
}

fn health<'details>(status: Option<&SummaryStatus>, impairments: impl Iterator<Item = &'details DateTime>) -> Health {
    match status {
        None | Some(SummaryStatus::NotApplicable) => Health::Unreported,
        Some(SummaryStatus::Ok) => Health::Healthy,
        Some(SummaryStatus::Impaired) => Health::Impaired { since: impairments.filter_map(moment).min(), reason: None },
        Some(_) => Health::Undetermined,
    }
}

fn is_over(event: &InstanceStatusEvent) -> bool { event.description().is_some_and(|text| ["[Completed]", "[Canceled]"].into_iter().any(|mark| text.starts_with(mark))) }

fn scheduled(event: &InstanceStatusEvent) -> Event {
    let kind = match event.code() {
        Some(EventCode::InstanceReboot | EventCode::SystemReboot) => EventKind::Reboot,
        Some(EventCode::InstanceStop) => EventKind::Stop,
        Some(EventCode::InstanceRetirement) => EventKind::Retirement,
        _ => EventKind::Maintenance,
    };
    Event {
        kind,
        id: event.instance_event_id().map(str::to_owned),
        description: event.description().map(str::to_owned),
        starts: event.not_before().and_then(moment),
        starts_by: event.not_before_deadline().and_then(moment),
        ends: event.not_after().and_then(moment),
    }
}

fn degradation(performance: &PerformanceStatusSummary) -> Option<Event> {
    (performance.status() == Some(&SummaryStatus::Impaired)).then(|| Event {
        kind: EventKind::Degradation,
        description: performance.remediation().map(|remedy| format!("AWS recommends: {remedy}")),
        starts: performance.impaired_since().and_then(moment),
        ..
    })
}

fn moment(at: &DateTime) -> Option<Timestamp> { at.to_jiff().ok() }

// --- [CONVERSIONS]

pub(crate) fn performance(kind: Option<&DiskKind>) -> (VolumeType, Option<i32>, Option<i32>) {
    let count = |rate: NonZero<u32>| rate.get().try_into().unwrap_or(i32::MAX);
    (kind.map_or(VolumeType::Gp3, |kind| kind.name.as_str().into()), kind.and_then(|kind| kind.iops).map(count), kind.and_then(|kind| kind.throughput).map(count))
}

fn addresses(instance: &types::Instance) -> Result<(Vec<IpAddr>, Vec<IpAddr>), ProviderError> {
    let interfaces = instance.network_interfaces().iter();
    let texts = interfaces.flat_map(|interface| {
        let ipv4 =
            interface.private_ip_addresses().iter().flat_map(|ip| [ip.association().and_then(|association| association.public_ip()).map(Either::Left), ip.private_ip_address().map(Either::Right)]);
        let ipv6 = interface.ipv6_addresses().iter().map(|ip| ip.ipv6_address().map(Either::Left));
        ipv4.chain(ipv6).flatten()
    });
    let parsed = texts.map(|text| match text {
        Either::Left(public) => public.parse::<IpAddr>().map(|ip| if ip.is_ipv4() || ip.is_global() { Either::Left(ip) } else { Either::Right(ip) }),
        Either::Right(private) => private.parse().map(Either::Right),
    });
    parsed.process_results(|addresses| addresses.partition_map(|address| address)).map_err(ProviderError::sdk(PROVIDER, "decode an EC2 address"))
}
