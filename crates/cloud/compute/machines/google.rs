use core::convert::identity;
use core::net::IpAddr;
use std::collections::HashMap;

use futures::future::{join, join_all};
use futures::{StreamExt, TryStreamExt};
use google_cloud_compute_v1::client::{Instances, ZoneOperations, Zones};
use google_cloud_compute_v1::model;
use google_cloud_compute_v1::model::instance::Status;
use google_cloud_compute_v1::model::{
    AccessConfig, AttachedDisk, AttachedDiskInitializeParams, Instance, InstancesSetLabelsRequest, InstancesSetMachineTypeRequest, Metadata, NetworkInterface, access_config, attached_disk, metadata,
};
use google_cloud_gax::options::RequestOptionsBuilder;
use google_cloud_gax::paginator::ItemPaginator;
use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::google::{Client, Location, Operation, optional, resource_path};
use zirbana_accounts::{Progress, Provider, ProviderError};

use super::{Change, CreateRequest, DiskRetention, Machine, MachineIdentity, NetworkAttachment, PowerState};
use crate::hardware::Hardware;
use crate::resource::{self, Submitted};
use crate::{disks, offers};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const OWNER_LABEL: &str = "owner";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Zone {
    pub project: String,
    pub name: String,
}

impl Zone {
    pub(crate) fn path<'link>(&self, link: &'link str) -> &'link str {
        let path = resource_path(link);
        path.strip_prefix("projects/").and_then(|path| path.split_once('/')).filter(|(project, _)| *project == self.project).map_or(path, |(_, path)| path)
    }
}

#[derive(Debug, Clone)]
pub struct Machines {
    pub(crate) client: Client,
    pub(crate) zone: Zone,
    pub(crate) machine_type: String,
}

impl Machines {
    #[must_use]
    pub const fn new(client: Client, zone: Zone, machine_type: String) -> Self { Self { client, zone, machine_type } }

    pub(crate) fn matches_size(&self, machine: &Machine) -> bool { self.machine_type == machine.size }

    pub(crate) async fn read(&self, id: &str) -> Result<Option<Machine>, ProviderError> {
        let provider = Provider::Google;
        let project = &self.zone.project;
        let Some(found) = describe(&instances(&self.client).await?, &self.zone, id).await? else { return Ok(None) };
        let missing = |field| ProviderError::sdk(provider, "read Compute Engine instance details")(format!("{id} has no {field}"));
        let name = |link: Option<&str>| link?.rsplit('/').next().filter(|name| !name.is_empty()).map(str::to_owned);
        let zone = name(found.zone.as_deref()).ok_or_else(|| missing("zone"))?;
        let immutable = found.id.ok_or_else(|| missing("numeric instance ID"))?;
        let size = name(found.machine_type.as_deref()).ok_or_else(|| missing("machine type"))?;
        let status = found.status.as_ref().ok_or_else(|| missing("status"))?;
        let state = status.name().ok_or_else(|| missing("status name"))?.to_owned();
        let location = Zone { project: project.clone(), name: zone.clone() };
        let (region, machine_type) = join(region(&self.client, &location), offers::google::machine_type(&self.client, &location, &size)).await;
        let external = found
            .network_interfaces
            .iter()
            .flat_map(|interface| interface.access_configs.iter().chain(&interface.ipv_6_access_configs))
            .flat_map(|config| config.nat_ip.as_deref().into_iter().chain(config.external_ipv_6.as_deref()));
        let internal = found.network_interfaces.iter().flat_map(|interface| interface.network_ip.as_deref().into_iter().chain(interface.ipv_6_address.as_deref()));
        let addresses = external
            .map(Either::Left)
            .chain(internal.map(Either::Right))
            .filter(|ip| !ip.as_ref().into_inner().is_empty())
            .map(|ip| ip.map_either(str::parse::<IpAddr>, str::parse::<IpAddr>).factor_err())
            .collect::<Result<Vec<_>, _>>()
            .map_err(ProviderError::sdk(provider, "decode a Compute Engine instance address"))?;
        let (public, private) = addresses.into_iter().unique().partition_map(identity);
        let hardware = machine_type
            .and_then(|machine_type| {
                machine_type.or_else(|| offers::google::custom_machine_type(&size)).ok_or_else(|| ProviderError::sdk(provider, "find the machine type")(format!("{size} is not listed in {zone}")))
            })
            .as_ref()
            .map_or_else(Hardware::unknown, offers::google::hardware);
        let gpus = match found.guest_accelerators.as_slice() {
            [] => hardware.gpus,
            cards => cards.iter().try_fold(0_u32, |total, device| total.checked_add(device.accelerator_count?.try_into().ok()?)),
        };
        let vcpus = found.advanced_machine_features.as_ref().map_or(hardware.vcpus, |features| match (features.visible_core_count, features.threads_per_core) {
            (None, None) => hardware.vcpus,
            (Some(cores), Some(threads)) => u32::try_from(cores).ok()?.checked_mul(threads.try_into().ok()?).filter(|&cpus| cpus > 0),
            _ => None,
        });
        let power = match status {
            Status::Running => PowerState::Running,
            Status::Stopped | Status::Terminated => PowerState::Stopped,
            Status::Suspended => PowerState::Suspended,
            Status::Deprovisioning | Status::Pending | Status::PendingStop | Status::Provisioning | Status::Repairing | Status::Staging | Status::Stopping | Status::Suspending =>
                PowerState::Transitioning,
            _ => PowerState::Unknown,
        };
        Ok(Some(Machine { id: immutable.to_string(), state, power, region: region?, zone: Some(zone), size, hardware: Hardware { vcpus, gpus, ..hardware }, public, private }))
    }

    pub(crate) async fn create(&self, launch: &Launch, request: &CreateRequest<'_>, public_key: &str) -> Result<Creation, ProviderError> {
        let &CreateRequest { name: description, owner, network: attachment, .. } = request;
        let name = instance_name(owner);
        let (network, subnetwork) = self.launch_network(launch, attachment)?;
        let interface = NetworkInterface::new()
            .set_or_clear_network(network)
            .set_or_clear_subnetwork(subnetwork)
            .set_access_configs(launch.external_ip.then(|| AccessConfig::new().set_type(access_config::Type::OneToOneNat)));
        let boot = AttachedDisk::new()
            .set_boot(true)
            .set_auto_delete(false)
            .set_initialize_params(AttachedDiskInitializeParams::new().set_source_image(&launch.image).set_labels([(OWNER_LABEL, owner.to_string())]));
        let body =
            Instance::new()
                .set_name(&name)
                .set_description(description)
                .set_machine_type(self.machine_type_path())
                .set_can_ip_forward(attachment.is_some_and(|attachment| attachment.ip_forwarding))
                .set_labels([(OWNER_LABEL, owner.to_string())])
                .set_metadata(Metadata::new().set_items([
                    metadata::Items::new().set_key("ssh-keys").set_value(format!("{}:{public_key}", launch.user)),
                    metadata::Items::new().set_key("block-project-ssh-keys").set_value("TRUE"),
                ]))
                .set_disks([boot])
                .set_network_interfaces([interface]);
        let answer = instances(&self.client)
            .await?
            .insert()
            .set_project(&self.zone.project)
            .set_zone(&self.zone.name)
            .set_request_id(owner.to_string())
            .with_idempotency(true)
            .set_body(body)
            .send()
            .await
            .map_err(ProviderError::sdk(Provider::Google, "insert the Compute Engine instance"))
            .map_err(ProviderError::mutation)?;
        let immutable = answer.target_id;
        let (operation, _) = Operation::submitted(&self.zone.project, Location::Zone(self.zone.name.clone()), &name, owner, answer)?;
        Ok(Creation { name, owner, immutable, operation: Some(operation) })
    }

    pub(crate) async fn recover(&self, _launch: &Launch, request: &CreateRequest<'_>, held: Option<&Creation>) -> Result<Option<Creation>, ProviderError> {
        if let Some(held) = held.filter(|held| held.immutable.is_some()) {
            return Ok(Some(held.clone()));
        }
        let owner = request.owner;
        let name = instance_name(owner);
        held.is_none_or(|held| held.name == name && held.owner == owner).ok_or_else(|| ProviderError::configuration(Provider::Google, &name, "the recorded instance has another name or owner"))?;
        let found = match describe(&instances(&self.client).await?, &self.zone, &name).await? {
            Some(instance) => {
                require_owner(&instance, &name, owner)?;
                Some(Creation { name, owner, immutable: instance.id, operation: None })
            }
            None => self.find_insert(&name, owner).await?,
        };
        Ok(match (found, held) {
            (found, None) => found,
            (found, Some(held)) => {
                let (immutable, operation) = found.map_or((None, None), |found| (found.immutable, found.operation));
                Some(Creation { immutable, operation: held.operation.clone().or(operation), ..held.clone() })
            }
        })
    }

    pub(crate) async fn is_created(&self, creation: &Creation) -> Result<bool, ProviderError> {
        let progress = match &creation.operation {
            Some(operation) => Progress::from_operation(operation.is_finished(&self.client).await)?,
            None => Progress::Expired,
        };
        match progress {
            Progress::Finished => Ok(true),
            Progress::Pending => Ok(false),
            Progress::Expired => {
                let Some(found) = describe(&instances(&self.client).await?, &self.zone, &creation.name).await? else { return Ok(false) };
                creation.immutable.map(|immutable| require_identity(&found, &creation.name, immutable)).transpose()?;
                require_owner(&found, &creation.name, creation.owner)?;
                Ok(matches!(found.status, Some(Status::Running | Status::Terminated | Status::Stopped | Status::Suspended)))
            }
        }
    }

    pub(crate) async fn adopt(&self, machine: MachineIdentity<'_>, request: Uuid) -> Result<Submitted, ProviderError> {
        let id = machine.id;
        let owner = machine.owner(Provider::Google)?.to_string();
        let client = instances(&self.client).await?;
        let current = existing(&client, &self.zone, machine).await?;
        match current.labels.get(OWNER_LABEL) {
            Some(label) if label == &owner => Ok(Submitted::new(id, None)),
            Some(label) => Err(ProviderError::sdk(Provider::Google, "adopt the Compute Engine instance")(format!("{id} already has recorded owner {label}"))),
            None => {
                let immutable = current.id;
                let fingerprint = current.label_fingerprint.ok_or_else(|| ProviderError::sdk(Provider::Google, "read the Compute Engine label fingerprint")(id.to_owned()))?;
                let labels = current.labels.into_iter().chain([(OWNER_LABEL.to_owned(), owner)]);
                let answer = client
                    .set_labels()
                    .set_project(&self.zone.project)
                    .set_zone(&self.zone.name)
                    .set_instance(id)
                    .set_request_id(request.to_string())
                    .with_idempotency(true)
                    .set_body(InstancesSetLabelsRequest::new().set_label_fingerprint(fingerprint).set_labels(labels))
                    .send()
                    .await
                    .map_err(ProviderError::sdk(Provider::Google, "adopt the Compute Engine instance"))
                    .map_err(ProviderError::mutation)?;
                submitted_in(&self.zone, id, immutable, request, answer)
            }
        }
    }

    pub(crate) async fn is_adopted(&self, machine: MachineIdentity<'_>) -> Result<bool, ProviderError> {
        let owner = machine.owner(Provider::Google)?;
        existing(&instances(&self.client).await?, &self.zone, machine).await.map(|current| labelled_owner(&current.labels) == Some(owner))
    }

    pub(crate) async fn update(&self, machine: MachineIdentity<'_>, change: Change, request: Uuid) -> Result<Submitted, ProviderError> {
        machine.owner(Provider::Google)?;
        match change {
            Change::Power(running) => self.power(machine, running, request).await,
            Change::Resize => self.resize(machine, request).await,
            Change::DiskRetention(retention) => self.retain_disks(machine, retention, request).await,
        }
    }

    async fn power(&self, machine: MachineIdentity<'_>, running: bool, request: Uuid) -> Result<Submitted, ProviderError> {
        let id = machine.id;
        let client = instances(&self.client).await?;
        let current = owned(&client, &self.zone, machine).await?;
        let answer = match (current.status, running) {
            (Some(Status::Running | Status::Provisioning | Status::Staging), true) | (Some(Status::Terminated | Status::Stopped | Status::Stopping | Status::PendingStop), false) =>
                return Ok(Submitted::new(id, None)),
            (Some(Status::Terminated | Status::Stopped), true) => client
                .start()
                .set_project(&self.zone.project)
                .set_zone(&self.zone.name)
                .set_instance(id)
                .set_request_id(request.to_string())
                .with_idempotency(true)
                .send()
                .await
                .map_err(ProviderError::sdk(Provider::Google, "start the Compute Engine instance")),
            (Some(Status::Running), false) => client
                .stop()
                .set_project(&self.zone.project)
                .set_zone(&self.zone.name)
                .set_instance(id)
                .set_request_id(request.to_string())
                .with_idempotency(true)
                .set_or_clear_discard_local_ssd(current.disks.iter().any(|disk| disk.r#type.as_ref() == Some(&attached_disk::Type::Scratch)).then_some(false))
                .send()
                .await
                .map_err(ProviderError::sdk(Provider::Google, "stop the Compute Engine instance")),
            (state, _) => return Err(ProviderError::sdk(Provider::Google, "change the Compute Engine instance's power state")(format!("{id} is {state:?}"))),
        }
        .map_err(ProviderError::mutation)?;
        submitted_in(&self.zone, id, current.id, request, answer)
    }

    async fn resize(&self, machine: MachineIdentity<'_>, request: Uuid) -> Result<Submitted, ProviderError> {
        let id = machine.id;
        let client = instances(&self.client).await?;
        let current = owned(&client, &self.zone, machine).await?;
        let desired = self.machine_type_path();
        match (current.machine_type.as_deref().map(|link| self.zone.path(link)), current.status) {
            (Some(actual), _) if actual == desired => Ok(Submitted::new(id, None)),
            (_, Some(Status::Terminated | Status::Stopped)) => {
                let answer = client
                    .set_machine_type()
                    .set_project(&self.zone.project)
                    .set_zone(&self.zone.name)
                    .set_instance(id)
                    .set_request_id(request.to_string())
                    .with_idempotency(true)
                    .set_body(InstancesSetMachineTypeRequest::new().set_machine_type(desired))
                    .send()
                    .await
                    .map_err(ProviderError::sdk(Provider::Google, "resize the stopped Compute Engine instance"))
                    .map_err(ProviderError::mutation)?;
                submitted_in(&self.zone, id, current.id, request, answer)
            }
            (_, state) => Err(ProviderError::sdk(Provider::Google, "resize the Compute Engine instance")(format!("{id} must be stopped, found {state:?}"))),
        }
    }

    async fn retain_disks(&self, machine: MachineIdentity<'_>, retention: DiskRetention, request: Uuid) -> Result<Submitted, ProviderError> {
        let id = machine.id;
        let client = instances(&self.client).await?;
        let Some(current) = describe(&client, &self.zone, id).await? else { return Ok(Submitted::new(id, None)) };
        require(&current, machine)?;
        let delete = retention == DiskRetention::Delete;
        let disks = self.persistent_disks(&current, machine, retention).await?;
        let Some(disk) = disks.into_iter().find(|disk| disk.auto_delete != Some(delete)) else { return Ok(Submitted::new(id, None)) };
        let disk_request = Uuid::new_v5(&request, disk.device.as_bytes());
        let answer = client
            .set_disk_auto_delete()
            .set_project(&self.zone.project)
            .set_zone(&self.zone.name)
            .set_instance(id)
            .set_device_name(disk.device)
            .set_auto_delete(delete)
            .set_request_id(disk_request.to_string())
            .with_idempotency(true)
            .send()
            .await
            .map_err(ProviderError::sdk(Provider::Google, "change the Compute Engine disk's deletion policy"))
            .map_err(ProviderError::mutation)?;
        submitted_in(&self.zone, id, current.id, disk_request, answer)
    }

    pub(crate) async fn delete(&self, machine: MachineIdentity<'_>, retention: DiskRetention, request: Uuid) -> Result<Submitted, ProviderError> {
        let id = machine.id;
        let client = instances(&self.client).await?;
        let Some(current) = describe(&client, &self.zone, id).await? else { return Ok(Submitted::new(id, None)) };
        require(&current, machine)?;
        match current.status {
            Some(Status::Deprovisioning) => Ok(Submitted::new(id, None)),
            Some(Status::Terminated | Status::Stopped) => {
                let delete = retention == DiskRetention::Delete;
                self.persistent_disks(&current, machine, retention)
                    .await?
                    .iter()
                    .all(|disk| disk.auto_delete == Some(delete))
                    .ok_or_else(|| ProviderError::sdk(Provider::Google, "delete the Compute Engine instance")(format!("{id} must be stopped with each disk configured for {retention:?}")))?;
                let answer = client
                    .delete()
                    .set_project(&self.zone.project)
                    .set_zone(&self.zone.name)
                    .set_instance(id)
                    .set_request_id(request.to_string())
                    .with_idempotency(true)
                    .send()
                    .await
                    .map_err(ProviderError::sdk(Provider::Google, "delete the stopped Compute Engine instance"))
                    .map_err(ProviderError::mutation)?;
                submitted_in(&self.zone, id, current.id, request, answer)
            }
            state => Err(ProviderError::sdk(Provider::Google, "delete the Compute Engine instance")(format!("{id} must be stopped, found {state:?}"))),
        }
    }

    pub(crate) async fn is_deleted(&self, machine: MachineIdentity<'_>) -> Result<bool, ProviderError> {
        machine.owner(Provider::Google)?;
        match describe(&instances(&self.client).await?, &self.zone, machine.id).await? {
            None => Ok(true),
            Some(current) => require(&current, machine).map(|()| false),
        }
    }

    pub(crate) async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { Progress::from_operation(operation.is_finished(&self.client).await) }

    fn machine_type_path(&self) -> String { format!("zones/{}/machineTypes/{}", self.zone.name, self.machine_type) }

    fn launch_network<'request>(&self, launch: &'request Launch, attachment: Option<&'request NetworkAttachment>) -> Result<(Option<&'request str>, Option<&'request str>), ProviderError> {
        let mismatch = |reason| ProviderError::sdk(Provider::Google, "resolve the Compute Engine launch network")(reason);
        let same = |declared: Option<&str>, bound: &str| declared.is_none_or(|declared| self.zone.path(declared) == self.zone.path(bound));
        match (launch.network.as_deref(), launch.subnetwork.as_deref(), attachment) {
            (network, subnetwork, Some(attachment)) if same(network, &attachment.network) && same(subnetwork, &attachment.subnet) => Ok((Some(&attachment.network), Some(&attachment.subnet))),
            (network, subnetwork, Some(attachment)) => Err(mismatch(format!("declared {network:?}/{subnetwork:?} differs from prepared {}/{}", attachment.network, attachment.subnet))),
            (None, None, None) => Err(mismatch("no explicit network or prepared network attachment".to_owned())),
            (network, subnetwork, None) => Ok((network, subnetwork)),
        }
    }

    async fn find_insert(&self, name: &str, owner: Uuid) -> Result<Option<Creation>, ProviderError> {
        let operations = self.client.open(async |credentials| ZoneOperations::builder().with_credentials(credentials).build().await).await?;
        let request = owner.to_string();
        let target = format!("zones/{}/instances/{name}", self.zone.name);
        let found = operations
            .list()
            .set_project(&self.zone.project)
            .set_zone(&self.zone.name)
            .set_filter(format!("clientOperationId = \"{request}\""))
            .by_item()
            .into_stream()
            .try_filter(|operation| {
                core::future::ready(
                    operation.operation_type.as_deref() == Some("insert")
                        && operation.client_operation_id.as_deref() == Some(request.as_str())
                        && operation.target_link.as_deref().is_some_and(|link| self.zone.path(link) == target),
                )
            })
            .take(2)
            .try_collect::<Vec<_>>()
            .await
            .map_err(ProviderError::sdk(Provider::Google, "recover the Compute Engine launch operation"))?;
        found
            .into_iter()
            .at_most_one()
            .map_err(|_| ProviderError::sdk(Provider::Google, "recover the Compute Engine launch operation")(format!("more than one operation matches {owner} and {name}")))?
            .map(|answer| {
                let immutable = answer.target_id;
                let (operation, _) = Operation::submitted(&self.zone.project, Location::Zone(self.zone.name.clone()), name, owner, answer)?;
                Ok(Creation { name: name.to_owned(), owner, immutable, operation: Some(operation) })
            })
            .transpose()
    }

    async fn persistent_disks<'instance>(&self, current: &'instance Instance, machine: MachineIdentity<'_>, retention: DiskRetention) -> Result<Vec<PersistentDisk<'instance>>, ProviderError> {
        let error = ProviderError::sdk(Provider::Google, "identify the Compute Engine disks affected by deletion");
        let attached = current
            .disks
            .iter()
            .filter(|disk| disk.r#type != Some(attached_disk::Type::Scratch))
            .map(|disk| {
                let (device, source) = disk.device_name.as_deref().zip(disk.source.as_deref()).ok_or_else(|| error("the instance returned a disk without a device name or source".to_owned()))?;
                Ok(PersistentDisk { device, source, auto_delete: disk.auto_delete })
            })
            .collect::<Result<Vec<_>, ProviderError>>()?;
        if retention == DiskRetention::Delete {
            let owner = machine.owner(Provider::Google)?;
            let client = disks::google::disks(&self.client).await?;
            let prefix = format!("zones/{}/disks/", self.zone.name);
            join_all(attached.iter().map(async |PersistentDisk { source, .. }| {
                let name = self.zone.path(source).strip_prefix(&prefix).filter(|name| !name.contains('/')).ok_or_else(|| error(format!("{source} is outside the configured project and zone")))?;
                let found = client
                    .get()
                    .set_project(&self.zone.project)
                    .set_zone(&self.zone.name)
                    .set_disk(name)
                    .send()
                    .await
                    .map_err(ProviderError::sdk(Provider::Google, "read a disk affected by deletion"))?;
                (found.id.is_some()
                    && found.name.as_deref() == Some(name)
                    && labelled_owner(&found.labels) == Some(owner)
                    && matches!(found.users.as_slice(), [user] if current.self_link.as_deref().is_some_and(|link| self.zone.path(user) == self.zone.path(link))))
                .ok_or_else(|| error(format!("{source} is missing, shared, or has another owner")))
            }))
            .await
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        }
        Ok(attached)
    }
}

#[derive(Debug, Clone)]
pub struct Launch {
    pub image: String,
    pub network: Option<String>,
    pub subnetwork: Option<String>,
    pub external_ip: bool,
    pub user: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Creation {
    pub name: String,
    pub owner: Uuid,
    pub immutable: Option<u64>,
    pub operation: Option<Operation>,
}

struct PersistentDisk<'instance> {
    device: &'instance str,
    source: &'instance str,
    auto_delete: Option<bool>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [INSTANCES]

pub(crate) async fn instances(client: &Client) -> Result<Instances, ProviderError> { client.open(async |credentials| Instances::builder().with_credentials(credentials).build().await).await }

fn instance_name(owner: Uuid) -> String { format!("vm-{}", owner.simple()) }

async fn describe(client: &Instances, zone: &Zone, id: &str) -> Result<Option<Instance>, ProviderError> {
    let answer = client.get().set_project(&zone.project).set_zone(&zone.name).set_instance(id).send().await;
    optional(answer, "read the Compute Engine instance")?
        .map(|instance| {
            (instance.name.as_deref() == Some(id))
                .then_some(instance)
                .ok_or_else(|| ProviderError::sdk(Provider::Google, "identify the Compute Engine instance")(format!("the provider returned a different name from {id}")))
        })
        .transpose()
}

async fn existing(client: &Instances, zone: &Zone, machine: MachineIdentity<'_>) -> Result<Instance, ProviderError> {
    let current = describe(client, zone, machine.id).await?.ok_or_else(|| ProviderError::configuration(Provider::Google, machine.id, "the instance does not exist"))?;
    require_identity(&current, machine.id, numeric(machine.immutable)?)?;
    Ok(current)
}

pub(crate) async fn owned(client: &Instances, zone: &Zone, machine: MachineIdentity<'_>) -> Result<Instance, ProviderError> {
    let current = existing(client, zone, machine).await?;
    has_owner(&current.labels, machine.owner)
        .then_some(current)
        .ok_or_else(|| ProviderError::sdk(Provider::Google, "observe Compute Engine instance ownership")(format!("{} has another owner", machine.id)))
}

fn require(current: &Instance, machine: MachineIdentity<'_>) -> Result<(), ProviderError> {
    require_identity(current, machine.id, numeric(machine.immutable)?)?;
    require_owner(current, machine.id, machine.owner(Provider::Google)?)
}

fn require_identity(found: &Instance, id: &str, expected: u64) -> Result<(), ProviderError> {
    (found.id == Some(expected)).ok_or_else(|| ProviderError::sdk(Provider::Google, "identify the Compute Engine instance")(format!("{id} has numeric ID {:?}, expected {expected}", found.id)))
}

fn require_owner(found: &Instance, id: &str, owner: Uuid) -> Result<(), ProviderError> {
    (labelled_owner(&found.labels) == Some(owner)).ok_or_else(|| ProviderError::sdk(Provider::Google, "observe Compute Engine instance ownership")(format!("{id} does not belong to {owner}")))
}

// --- [RESOURCES]

pub(crate) fn numeric(id: &str) -> Result<u64, ProviderError> { id.parse().map_err(ProviderError::sdk(Provider::Google, "decode the Compute Engine immutable ID")) }

pub(crate) fn labelled_owner(labels: &HashMap<String, String>) -> Option<Uuid> { labels.get(OWNER_LABEL)?.parse().ok() }

pub(crate) fn has_owner(labels: &HashMap<String, String>, expected: Option<Uuid>) -> bool { labels.get(OWNER_LABEL) == expected.map(|owner| owner.to_string()).as_ref() }

pub(crate) async fn region(client: &Client, zone: &Zone) -> Result<String, ProviderError> {
    let zones = client.open(async |credentials| Zones::builder().with_credentials(credentials).build().await).await?;
    let found = zones.get().set_project(&zone.project).set_zone(&zone.name).send().await.map_err(ProviderError::sdk(Provider::Google, "read the Compute Engine zone"))?;
    found
        .region
        .as_deref()
        .and_then(|link| link.rsplit('/').next())
        .filter(|region| !region.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| ProviderError::sdk(Provider::Google, "locate the Compute Engine region")(zone.name.as_str()))
}

pub(crate) fn submitted_in(zone: &Zone, id: &str, immutable: Option<u64>, request: Uuid, answer: model::Operation) -> Result<Submitted, ProviderError> {
    submitted(&zone.project, Location::Zone(zone.name.clone()), id, immutable, request, answer)
}

pub(crate) fn submitted(project: &str, location: Location, id: &str, immutable: Option<u64>, request: Uuid, answer: model::Operation) -> Result<Submitted, ProviderError> {
    immutable
        .zip(answer.target_id)
        .is_none_or(|(expected, actual)| expected == actual)
        .ok_or_else(|| ProviderError::sdk(Provider::Google, "read the Compute Engine operation")(format!("request {request} for {id} changed another resource")).unconfirmed())?;
    Operation::submitted(project, location, id, request, answer).map(|(operation, _)| Submitted::new(id, Some(resource::Operation::Google(operation))))
}
