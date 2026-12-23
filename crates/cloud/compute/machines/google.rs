use core::convert::identity;
use core::future::ready;
use core::net::IpAddr;
use std::collections::HashMap;

use async_trait::async_trait;
use futures::TryStreamExt;
use futures::future::join;
use google_cloud_compute_v1::client::{Instances, ZoneOperations, Zones};
use google_cloud_compute_v1::model::instance::Status;
use google_cloud_compute_v1::model::{
    self, AccessConfig, AttachedDisk, AttachedDiskInitializeParams, InstancesSetLabelsRequest, InstancesSetMachineTypeRequest, Metadata, access_config, attached_disk, metadata,
};
use google_cloud_gax::options::RequestOptionsBuilder;
use google_cloud_gax::paginator::ItemPaginator;
use itertools::{Either, Itertools};
use jiff::Timestamp;
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Location, resource_path, submitted};
use zirbana_accounts::google::{Client, optional};
use zirbana_accounts::{Operation, Progress, Provider, ProviderError};

use super::{CreateRequest, DiskDisposition, DiskRetention, Instance, Machine, MachineDisk, MachineProvider, NetworkInterface, PowerState, Receipt};
use crate::disks::Disk;
use crate::hardware::Hardware;
use crate::offers::{self, Offer};
use crate::resource::{Lookup, Observation, Scope, recorded};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Google;

const OWNER_LABEL: &str = "owner";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ZONES]

macro_rules! submit {
    ($place:expr, $location:expr, $call:expr, $request:expr, $operation:literal) => {{
        let answer = $call.set_project(&$place.project).set_request_id($request.to_string()).with_idempotency(true).send().await;
        answer.map_err(zirbana_accounts::google::write_error($operation)).and_then(|answer| zirbana_accounts::compute_engine::submitted(&$place.project, &$location, answer))
    }};
}

pub(crate) use submit;

#[derive(Debug, Clone)]
pub struct Zone {
    pub client: Client,
    pub project: String,
    pub name: String,
}

impl Zone {
    pub(crate) fn location(&self) -> Location { Location::Zone(self.name.clone()) }

    pub(crate) fn path<'link>(&self, link: &'link str) -> &'link str {
        let path = resource_path(link);
        path.strip_prefix("projects/").and_then(|path| path.split_once('/')).filter(|(project, _)| *project == self.project).map_or(path, |(_, path)| path)
    }

    pub(crate) async fn region(&self) -> Result<String, ProviderError> {
        let zones = self.client.open(async |credentials| Zones::builder().with_credentials(credentials).build().await).await?;
        let found = zones.get().set_project(&self.project).set_zone(&self.name).send().await.map_err(ProviderError::sdk(PROVIDER, "read the Compute Engine zone"))?;
        last(found.region.as_deref()).ok_or_else(|| ProviderError::incomplete(PROVIDER, &self.name))
    }

    pub(crate) async fn instances(&self) -> Result<Instances, ProviderError> { self.client.open(async |credentials| Instances::builder().with_credentials(credentials).build().await).await }

    pub(crate) async fn native(&self, lookup: Lookup<'_>) -> Result<Option<model::Instance>, ProviderError> {
        let answer = self.instances().await?.get().set_project(&self.project).set_zone(&self.name).set_instance(name_of("vm", lookup)).send().await;
        owned(optional(answer, "read the Compute Engine instance")?, lookup, |found| &found.labels)
    }

    pub(crate) async fn identified(&self, machine: &Observation<Instance>) -> Result<model::Instance, ProviderError> {
        let id = &machine.identity.id;
        let native = self.native(Lookup::Id(id)).await?.ok_or_else(|| refused(id, "it does not exist"))?;
        recorded(PROVIDER, Some(describe(&native)?), (id, &machine.identity.immutable), machine.owner)?;
        Ok(native)
    }
}

#[async_trait(?Send)]
impl Scope for Zone {
    fn provider(&self) -> Provider { PROVIDER }

    async fn instance(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Instance>>, ProviderError> { self.native(lookup).await?.as_ref().map(describe).transpose() }

    async fn disk(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Disk>>, ProviderError> { self.read_disk(lookup).await }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.client.status(operation).await }
}

// --- [MACHINES]

#[derive(Debug, Clone)]
pub struct Machines {
    pub zone: Zone,
    pub machine_type: String,
    pub launch: Option<Launch>,
}

#[derive(Debug, Clone)]
pub struct Launch {
    pub image: String,
    pub network: Option<String>,
    pub subnetwork: Option<String>,
    pub external_ip: bool,
    pub user: String,
}

#[async_trait(?Send)]
impl MachineProvider for Machines {
    fn create_is_idempotent(&self) -> bool { true }

    fn scope(&self) -> &dyn Scope { &self.zone }

    fn matches_size(&self, size: &str, _: &Hardware) -> bool { self.machine_type == size }

    async fn read(&self, id: &str) -> Result<Option<Machine>, ProviderError> {
        let Some(native) = self.zone.native(Lookup::Id(id)).await? else { return Ok(None) };
        let Observation { identity: held, observed: Instance { size, power, .. }, .. } = describe(&native)?;
        let (region, listed) = join(self.zone.region(), offers::google::machine_type(&self.zone, &size)).await;
        let external = native.network_interfaces.iter().flat_map(|interface| interface.access_configs.iter().chain(&interface.ipv_6_access_configs));
        let external = external.flat_map(|config| config.nat_ip.as_deref().into_iter().chain(config.external_ipv_6.as_deref())).map(Either::Left);
        let internal = native.network_interfaces.iter().flat_map(|interface| interface.network_ip.as_deref().into_iter().chain(interface.ipv_6_address.as_deref())).map(Either::Right);
        let addresses = external.chain(internal).filter(|ip| !ip.as_ref().into_inner().is_empty()).map(|ip| ip.map_either(str::parse::<IpAddr>, str::parse::<IpAddr>).factor_err());
        let addresses = addresses.collect::<Result<Vec<_>, _>>().map_err(ProviderError::sdk(PROVIDER, "decode an instance address"))?;
        let (public, private) = addresses.into_iter().unique().partition_map(identity);
        let hardware = listed
            .and_then(|listed| listed.or_else(|| offers::google::custom_machine_type(&size)).ok_or_else(|| ProviderError::configuration(PROVIDER, &size, "the zone lists no such machine type")))
            .as_ref()
            .map_or_else(Hardware::unknown, offers::google::hardware);
        let gpus = match native.guest_accelerators.as_slice() {
            [] => hardware.gpus,
            cards => cards.iter().try_fold(0_u32, |total, card| total.checked_add(card.accelerator_count?.try_into().ok()?)),
        };
        let vcpus = match native.advanced_machine_features.as_ref().map(|features| (features.visible_core_count, features.threads_per_core)) {
            None | Some((None, None)) => hardware.vcpus,
            Some((cores, threads)) => cores.zip(threads).and_then(|(cores, threads)| u32::try_from(cores.checked_mul(threads)?).ok()).filter(|&cpus| cpus > 0),
        };
        Ok(Some(Machine {
            id: held.immutable,
            state: native.status.as_ref().and_then(Status::name).unwrap_or_default().to_owned(),
            power,
            region: region?,
            zone: Some(self.zone.name.clone()),
            size,
            hardware: Hardware { vcpus, gpus, ..hardware },
            public,
            private,
        }))
    }

    async fn offer(&self, at: Timestamp) -> Result<Offer, ProviderError> { offers::google::read(self, at).await }

    async fn create(&self, request: &CreateRequest<'_>) -> Result<Receipt, ProviderError> {
        let launch = self.launch.as_ref().ok_or_else(|| refused(request.name, "creating an instance needs its launch settings"))?;
        let owner = request.owner;
        let network = self.selected(launch.network.as_deref(), request.network.map(|held| held.network.as_str()))?;
        let subnetwork = self.selected(launch.subnetwork.as_deref(), request.network.map(|held| held.subnet.as_str()))?;
        (network.is_some() || subnetwork.is_some()).ok_or_else(|| refused(request.name, "an instance needs a network, a subnetwork or a prepared network"))?;
        let name = name_of("vm", Lookup::Owner(owner));
        let interface = model::NetworkInterface::new()
            .set_or_clear_network(network)
            .set_or_clear_subnetwork(subnetwork)
            .set_access_configs(launch.external_ip.then(|| AccessConfig::new().set_type(access_config::Type::OneToOneNat)));
        let boot = AttachedDiskInitializeParams::new().set_source_image(&launch.image).set_labels(labels(owner));
        let metadata = [("ssh-keys", format!("{}:{}", launch.user, request.public_key)), ("block-project-ssh-keys", "TRUE".to_owned())];
        let body = model::Instance::new()
            .set_name(&name)
            .set_description(request.name)
            .set_machine_type(self.machine_type_path())
            .set_can_ip_forward(request.network.is_some_and(|held| held.ip_forwarding))
            .set_labels(labels(owner))
            .set_metadata(Metadata::new().set_items(metadata.map(|(key, value)| metadata::Items::new().set_key(key).set_value(value))))
            .set_disks([AttachedDisk::new().set_boot(true).set_auto_delete(false).set_initialize_params(boot)])
            .set_network_interfaces([interface]);
        let operation = submit!(self.zone, self.zone.location(), self.zone.instances().await?.insert().set_zone(&self.zone.name).set_body(body), owner, "create the Compute Engine instance")?;
        Ok(Receipt::new(name, None, owner, operation))
    }

    async fn find_creation(&self, owner: Uuid, _: Option<&Receipt>) -> Result<Option<Receipt>, ProviderError> {
        let operations = self.zone.client.open(async |credentials| ZoneOperations::builder().with_credentials(credentials).build().await).await?;
        let request = owner.to_string();
        let filter = format!("clientOperationId = {request:?}");
        let found = operations.list().set_project(&self.zone.project).set_zone(&self.zone.name).set_filter(filter).by_item().into_stream();
        let found = found.try_filter(|held| ready(held.operation_type.as_deref() == Some("insert") && held.client_operation_id.as_ref() == Some(&request))).try_next().await;
        let Some(held) = found.map_err(ProviderError::sdk(PROVIDER, "find the instance's creation"))? else { return Ok(None) };
        submitted(&self.zone.project, &self.zone.location(), held).map(|operation| Some(Receipt::new(name_of("vm", Lookup::Owner(owner)), None, owner, operation)))
    }

    async fn adopt(&self, machine: &Observation<Instance>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &machine.identity.id;
        let native = self.zone.identified(machine).await?;
        let body = InstancesSetLabelsRequest::new().set_or_clear_label_fingerprint(native.label_fingerprint).set_labels(native.labels.into_iter().chain(labels(owner)));
        let call = self.zone.instances().await?.set_labels().set_zone(&self.zone.name).set_instance(id).set_body(body);
        submit!(self.zone, self.zone.location(), call, owner, "label the Compute Engine instance with its owner").map(Some)
    }

    async fn set_power(&self, machine: &Observation<Instance>, running: bool, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (client, id) = (self.zone.instances().await?, &machine.identity.id);
        if running {
            submit!(self.zone, self.zone.location(), client.start().set_zone(&self.zone.name).set_instance(id), request, "start the Compute Engine instance")
        } else {
            let scratch = self.zone.identified(machine).await?.disks.iter().any(|disk| disk.r#type == Some(attached_disk::Type::Scratch));
            let call = client.stop().set_zone(&self.zone.name).set_instance(id).set_or_clear_discard_local_ssd(scratch.then_some(false));
            submit!(self.zone, self.zone.location(), call, request, "stop the Compute Engine instance")
        }
        .map(Some)
    }

    async fn resize(&self, machine: &Observation<Instance>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let body = InstancesSetMachineTypeRequest::new().set_machine_type(self.machine_type_path());
        let call = self.zone.instances().await?.set_machine_type().set_zone(&self.zone.name).set_instance(&machine.identity.id).set_body(body);
        submit!(self.zone, self.zone.location(), call, request, "resize the Compute Engine instance").map(Some)
    }

    async fn retain_disks(&self, machine: &Observation<Instance>, retention: DiskDisposition, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &machine.identity.id;
        let disk = machine.observed.disks.iter().find(|disk| disk.retention != retention.for_disk(disk));
        let (device, wanted) = disk.and_then(|disk| Some((disk.interface.as_deref()?, retention.for_disk(disk)))).ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
        let call = self.zone.instances().await?.set_disk_auto_delete().set_zone(&self.zone.name).set_instance(id);
        let call = call.set_device_name(device).set_auto_delete(wanted == DiskRetention::Delete);
        submit!(self.zone, self.zone.location(), call, Uuid::new_v5(&request, device.as_bytes()), "change the disk's deletion policy").map(Some)
    }

    async fn delete(&self, machine: &Observation<Instance>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let call = self.zone.instances().await?.delete().set_zone(&self.zone.name).set_instance(&machine.identity.id);
        submit!(self.zone, self.zone.location(), call, request, "delete the Compute Engine instance").map(Some)
    }
}

impl Machines {
    fn machine_type_path(&self) -> String { format!("zones/{}/machineTypes/{}", self.zone.name, self.machine_type) }

    fn selected<'request>(&self, declared: Option<&'request str>, prepared: Option<&'request str>) -> Result<Option<&'request str>, ProviderError> {
        match (declared, prepared) {
            (Some(declared), Some(prepared)) if self.zone.path(declared) != self.zone.path(prepared) => Err(refused(declared, "the declared network differs from the prepared one")),
            (declared, prepared) => Ok(prepared.or(declared)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn describe(native: &model::Instance) -> Result<Observation<Instance>, ProviderError> {
    let missing = || ProviderError::incomplete(PROVIDER, native.name.as_deref().unwrap_or("a Compute Engine instance"));
    let disks = native.disks.iter().filter(|disk| disk.r#type != Some(attached_disk::Type::Scratch)).map(|disk| MachineDisk {
        id: last(disk.source.as_deref()),
        interface: disk.device_name.clone(),
        retention: if disk.auto_delete == Some(true) { DiskRetention::Delete } else { DiskRetention::Retain },
        boot: disk.boot == Some(true),
    });
    let interfaces = native.network_interfaces.iter().filter_map(|interface| Some(NetworkInterface { id: interface.name.clone()?, primary: false }));
    let observed = Instance {
        size: last(native.machine_type.as_deref()).ok_or_else(missing)?,
        hardware: Hardware::default(),
        power: match native.status.as_ref().ok_or_else(missing)? {
            Status::Pending | Status::Provisioning | Status::Staging | Status::Repairing => PowerState::Starting,
            Status::Running => PowerState::Running,
            Status::PendingStop | Status::Stopping | Status::Suspending => PowerState::Stopping,
            Status::Stopped | Status::Terminated => PowerState::Stopped,
            Status::Suspended => PowerState::Suspended,
            Status::Deprovisioning => PowerState::Deleting,
            _ => PowerState::Unknown,
        },
        disks: disks.collect(),
        interfaces: interfaces.collect(),
    };
    let ready = !matches!(observed.power, PowerState::Starting | PowerState::Unknown);
    found_as(native.name.clone(), native.id, labelled_owner(&native.labels), ready, observed)
}

pub(crate) fn last(link: Option<&str>) -> Option<String> { link?.rsplit('/').next().filter(|name| !name.is_empty()).map(str::to_owned) }

pub(crate) fn name_of(kind: &str, lookup: Lookup<'_>) -> String {
    match lookup {
        Lookup::Id(name) => name.to_owned(),
        Lookup::Owner(owner) => format!("{kind}-{}", owner.simple()),
    }
}

pub(crate) fn labels(owner: Uuid) -> [(String, String); 1] { [(OWNER_LABEL.to_owned(), owner.to_string())] }

pub(crate) fn labelled_owner(labels: &HashMap<String, String>) -> Option<Uuid> { labels.get(OWNER_LABEL)?.parse().ok() }

pub(crate) fn owned<T>(found: Option<T>, lookup: Lookup<'_>, labels: impl FnOnce(&T) -> &HashMap<String, String>) -> Result<Option<T>, ProviderError> {
    let is_foreign = found.as_ref().is_some_and(|found| matches!(lookup, Lookup::Owner(owner) if labelled_owner(labels(found)) != Some(owner)));
    (!is_foreign).then_some(found).ok_or_else(|| refused(lookup, "the resource with the derived name has another owner"))
}

pub(crate) fn found_as<T>(name: Option<String>, id: Option<u64>, owner: Option<Uuid>, ready: bool, observed: T) -> Result<Observation<T>, ProviderError> {
    let (name, id) = name.zip(id).ok_or_else(|| ProviderError::incomplete(PROVIDER, "a Compute Engine resource"))?;
    Ok(Observation::new(name, id.to_string(), owner, ready, observed))
}

pub(crate) fn refused(resource: impl core::fmt::Display, reason: &'static str) -> ProviderError { ProviderError::configuration(PROVIDER, resource, reason) }
