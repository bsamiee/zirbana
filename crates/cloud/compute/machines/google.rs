use core::num::NonZero;
use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::TryStreamExt;
use google_cloud_compute_v1::model::{
    self, AccessConfig, AttachedDisk, AttachedDiskInitializeParams, InstancesSetMachineTypeRequest, MachineType, Metadata, Scheduling, access_config, attached_disk, instances, metadata,
};
use google_cloud_compute_v1::{client, model::instance::Status, model::network_interface::StackType, model::scheduling::OnHostMaintenance, model::upcoming_maintenance::MaintenanceReasons};
use google_cloud_oslogin_common::model::SshPublicKey;
use google_cloud_oslogin_v1::client::OsLoginService;
use itertools::Itertools;
use jiff::Timestamp;
use uuid::Uuid;
use zirbana_accounts::google::compute_engine::{self, Native, Path, last, marks, resource_path};
use zirbana_accounts::google::{Mutation, PROVIDER, Project, located, optional};
use zirbana_accounts::{Kind, Location, Natives, Observation, Operation, Owner, ProviderError, Refusal, Scope, Submission};

use super::{AddressScope, Change, DiskRetention, Lifecycle, LocalStorage, Machine, MachineDisk, NetworkInterface, Power, PowerState, Recovery, Request, addresses};
use crate::accounts::{Compute, Suppliers};
use crate::attachments::Attachment;
use crate::disks;
use crate::hardware::{self, DiskKind, Hardware};
use crate::health::{Event, EventKind, Health, Report};
use crate::logins::{KeyAuthority, KeyChange, LoginKey, ssh_port_script};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const EXTERNAL_IPV6: &str = "External IPv6";

const SSH_KEYS: &str = "ssh-keys";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub image: String,
    pub network: Option<String> = None,
    pub subnetwork: Option<String> = None,
    pub external_ip: bool = false,
    pub ipv6: Option<AddressScope> = None,
    pub ip_forwarding: bool = false,
}

#[derive(Debug, Default)]
pub struct Instances(BTreeMap<[String; 2], model::Instance>);

impl Instances {
    pub(crate) async fn read(project: &Project, users: Vec<String>) -> Result<Self, ProviderError> {
        let instances = match *users.iter().filter_map(|user| instance(project, user)).unique().collect::<Vec<_>>() {
            [] => Vec::new(),
            [(zone, name)] => Vec::from_iter(model::Instance::read(project, Path { place: compute_engine::Location::Zone(zone), name }).await?),
            [_, _, ..] => model::Instance::list(project, None).try_collect().await?,
        };
        Ok(Self(instances.into_iter().filter_map(|instance| Some(([last(instance.zone.as_deref())?, instance.name.clone()?], instance))).collect()))
    }

    pub(crate) fn attachments<'read>(&'read self, project: &'read Project, users: &'read [String]) -> impl Iterator<Item = (Attachment, Option<&'read model::Instance>)> {
        users.iter().map(move |user| match instance(project, user) {
            Some((zone, name)) => {
                let (location, found) = (located(Location { region: None, zone: Some(zone.to_owned()) }), self.0.get(&[zone, name].map(str::to_owned)));
                (Attachment { machine: name.to_owned(), immutable: found.and_then(|instance| instance.id).map(|id| id.to_string()), location, .. }, found)
            }
            None => (Attachment { machine: resource_path(user).to_owned(), .. }, None),
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MACHINES]

impl Kind<Project> for Machine {
    type Native = model::Instance;
    type Related = BTreeMap<[String; 2], Result<MachineType, ProviderError>>;

    async fn related(project: &Project, instances: &[model::Instance]) -> Result<Self::Related, ProviderError> {
        let listed = async |[zone, name]: [String; 2]| hardware::google::machine_type(project, &zone, &name).await;
        Ok(hardware::machine_types(instances.iter().filter_map(machine_type), listed).await)
    }

    fn observe(_: &Project, native: model::Instance, listed: &Self::Related) -> Result<Observation<Self>, ProviderError> {
        let missing = || ProviderError::incomplete(PROVIDER, native.name.as_deref().unwrap_or("a Compute Engine instance"));
        let kind = machine_type(&native).ok_or_else(missing)?;
        let status = native.status.as_ref().ok_or_else(missing)?;
        let interfaces = &native.network_interfaces;
        let hardware = listed.get(&kind).map_or_default(|listed| listed.as_ref().map_or_else(Hardware::unknown, hardware::google::hardware));
        let attached = native.guest_accelerators.iter().map(|card| (card.accelerator_type.as_deref().and_then(|link| link.rsplit('/').next()), card.accelerator_count));
        let gpus = hardware.gpus.and_then(|included| Some(hardware::google::gpus(attached)?.max(included)));
        let [_, size] = kind;
        let vcpus = match native.advanced_machine_features.as_ref().map(|features| (features.visible_core_count, features.threads_per_core)) {
            None | Some((None, None)) => hardware.vcpus,
            Some((cores, threads)) => cores.zip(threads).and_then(|(cores, threads)| u32::try_from(cores.checked_mul(threads)?).ok()).and_then(NonZero::new).map(NonZero::get),
        };
        let (local, attached): (Vec<_>, Vec<_>) = native.disks.iter().partition(|disk| disk.r#type == Some(attached_disk::Type::Scratch));
        let disks = attached.into_iter().map(|disk| MachineDisk {
            id: id_from_link(disk.source.as_deref()),
            interface: disk.device_name.clone(),
            retention: DiskRetention::deleted(disk.auto_delete == Some(true)),
            boot: disk.boot == Some(true),
        });
        let power = match status {
            Status::Pending | Status::Provisioning | Status::Staging | Status::Repairing => PowerState::Starting,
            Status::Running => PowerState::Running,
            Status::PendingStop | Status::Stopping | Status::Suspending => PowerState::Stopping,
            Status::Stopped | Status::Terminated => PowerState::Stopped,
            Status::Suspended => PowerState::Suspended,
            Status::Deprovisioning => PowerState::Deleting,
            _ => PowerState::Unknown,
        };
        let public = interfaces.iter().flat_map(|interface| interface.access_configs.iter().chain(&interface.ipv_6_access_configs)).flat_map(|config| [&config.nat_ip, &config.external_ipv_6]);
        let private = interfaces.iter().flat_map(|interface| [&interface.network_ip, &interface.ipv_6_address]);
        let local = if local.is_empty() { LocalStorage::None } else { LocalStorage::Data };
        let group = item(native.metadata.as_ref(), "created-by").and_then(|creator| creator.split_once("/instanceGroupManagers/"));
        let machine = Self {
            state: status.name().unwrap_or_default().to_owned(),
            power,
            lifecycle: if hardware::google::chips(&size).is_some() { Lifecycle::Ephemeral } else { Lifecycle::Persistent { local } },
            recovery: group.map(|(_, group)| Recovery::Group(group.to_owned())),
            size: Some(size),
            hardware: Hardware { vcpus, gpus, ..hardware },
            disks: disks.collect(),
            interfaces: interfaces.iter().filter_map(|interface| interface.name.as_deref()).map(|name| NetworkInterface { id: name.to_owned(), primary: name == "nic0" }).collect(),
            public: addresses(PROVIDER, public.flatten().map(String::as_str))?,
            private: addresses(PROVIDER, private.flatten().map(String::as_str))?,
            ..
        };
        let observation = native.observation(power.into(), machine)?;
        Ok(Observation { name: native.description.filter(|text| !text.is_empty()).or(observation.name), ..observation })
    }

    fn id(_: &Project, _: &Request<'_>, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(Owner::name("vm", owner))) }

    fn check(project: &Project, request: &Request<'_>) -> Result<(), ProviderError> {
        interface(request)?;
        request.order.size.name(PROVIDER).and(project.zone()).map(drop)
    }

    async fn create(project: &Project, request: Self::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (launch, interface) = (request.launch::<Launch>(PROVIDER)?, interface(&request)?);
        let (zone, size) = (project.zone()?, request.order.size.name(PROVIDER)?);
        let (kind, iops, throughput) = performance(zone, request.order.boot.kind.as_ref());
        let image = if launch.image.contains('/') { launch.image.clone() } else { format!("global/images/{}", launch.image) };
        let boot = AttachedDiskInitializeParams::new()
            .set_source_image(image)
            .set_labels(marks(owner))
            .set_or_clear_disk_size_gb(request.order.boot.bytes.map(|bytes| PROVIDER.gibibytes::<i64>(bytes)).transpose()?)
            .set_or_clear_disk_type(kind)
            .set_or_clear_provisioned_iops(iops)
            .set_or_clear_provisioned_throughput(throughput);
        let done = format!("/var/lib/{}", Owner::name("ssh-port", owner));
        let once = request.port.map(|port| ("startup-script", format!("test -e {done} || {{\n{}\ntouch {done}\n}}", ssh_port_script(port))));
        let is_pinned = stops_for_maintenance(&hardware::google::machine_type(project, zone, size).await?);
        let login = admit(project, request.login).await?;
        let instance = model::Instance::new()
            .set_description(request.name)
            .set_machine_type(format!("zones/{zone}/machineTypes/{size}"))
            .set_or_clear_scheduling(is_pinned.then(|| Scheduling::new().set_on_host_maintenance(OnHostMaintenance::Terminate)))
            .set_can_ip_forward(launch.ip_forwarding)
            .set_labels(marks(owner))
            .set_metadata(Metadata::new().set_items(login.into_iter().chain(once).map(|(key, value)| metadata::Items::new().set_key(key).set_value(value))))
            .set_disks([AttachedDisk::new().set_boot(true).set_auto_delete(false).set_initialize_params(boot)])
            .set_network_interfaces([interface]);
        project.insert::<Self, _>(&request, owner, instance).await
    }

    async fn mark(project: &Project, machine: &Observation<Self>, owner: Uuid) -> Result<Operation, ProviderError> {
        disks::mark(project, machine, owner).await?.then([Natives::<model::Instance>::tag(project, (), machine, owner)]).await
    }

    async fn apply(project: &Project, machine: &Observation<Self>, change: &Self::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let path = model::Instance::at(project, machine)?;
        let (zone, name) = (path.place.name(), path.name);
        match (change, machine.observed.power) {
            (Change::Power(Power::On | Power::Off), PowerState::Suspended) => instances::ResumeRequest::new().set_zone(zone).set_instance(name).submit(project).await,
            (Change::Power(Power::On), _) => instances::StartRequest::new().set_zone(zone).set_instance(name).submit(project).await,
            (Change::Power(stop), _) => {
                let call = instances::StopRequest::new().set_zone(zone).set_instance(name).set_discard_local_ssd(true);
                call.set_no_graceful_shutdown(*stop == Power::Cut).submit(project).await
            }
            (Change::Resize(size), _) => {
                let body = InstancesSetMachineTypeRequest::new().set_machine_type(format!("zones/{zone}/machineTypes/{}", size.name(PROVIDER)?));
                instances::SetMachineTypeRequest::new().set_zone(zone).set_instance(name).set_body(body).submit(project).await
            }
            (Change::Retain(disposition), _) => {
                disks::check_exclusive(project, machine, Some(*disposition)).await?;
                let Some((disk, retention)) = disposition.changes(&machine.observed).next() else { return Ok(Operation::default()) };
                let device = disk.interface.as_deref().ok_or_else(|| ProviderError::incomplete(PROVIDER, name))?;
                let call = instances::SetDiskAutoDeleteRequest::new().set_zone(zone).set_instance(name).set_device_name(device);
                call.set_auto_delete(retention == DiskRetention::Delete).submit(project).await
            }
        }
    }

    async fn check_removal(project: &Project, machine: &Observation<Self>) -> Result<(), ProviderError> { disks::check_exclusive(project, machine, None).await }
}

fn machine_type(instance: &model::Instance) -> Option<[String; 2]> { Some([last(instance.zone.as_deref()).unwrap_or_default(), last(instance.machine_type.as_deref())?]) }

fn interface(request: &Request<'_>) -> Result<model::NetworkInterface, ProviderError> {
    let Launch { network, subnetwork, external_ip, ipv6, .. } = request.launch::<Launch>(PROVIDER)?;
    (network.is_some() || subnetwork.is_some()).ok_or_else(|| PROVIDER.refuse(request.name, "an instance needs a network or a subnetwork"))?;
    let interface = model::NetworkInterface::new()
        .set_or_clear_network(network.as_deref())
        .set_or_clear_subnetwork(subnetwork.as_deref())
        .set_access_configs(external_ip.then(|| AccessConfig::new().set_type(access_config::Type::OneToOneNat)))
        .set_or_clear_stack_type(ipv6.map(|_| StackType::Ipv4Ipv6));
    let external = (*ipv6 == Some(AddressScope::Public)).then(|| AccessConfig::new().set_type(access_config::Type::DirectIpv6).set_name(EXTERNAL_IPV6));
    Ok(interface.set_ipv_6_access_configs(external))
}

fn stops_for_maintenance(kind: &MachineType) -> bool {
    let name = kind.name.as_deref().unwrap_or_default();
    let migrated = if name.starts_with("z3-") { 18_000 } else { 42_000 };
    !kind.accelerators.is_empty() || name.starts_with("h4d-") || name.ends_with("-metal") || hardware::google::bundled_gibibytes(kind) > Some(migrated)
}

fn instance<'user>(project: &'user Project, user: &'user str) -> Option<(&'user str, &'user str)> {
    let path = model::Instance::path(project, &project.location, user).ok()?;
    Some((path.place.name(), path.name))
}

// --- [ACCOUNTS]

#[async_trait]
impl Compute for Project {
    fn suppliers(&self) -> Suppliers<'_> { Suppliers { disks: Some(self), snapshots: Some(self), images: Some(self), addresses: Some(self) } }

    async fn health(&self, machine: &Observation<Machine>) -> Result<Report, ProviderError> {
        let model::Instance { status, status_message, resource_status, scheduling, .. } = Machine::current(self, machine).await?;
        let announced = resource_status.and_then(|status| status.upcoming_maintenance).map(|maintenance| {
            let kind = match scheduling.map(|scheduling| (scheduling.on_host_maintenance, scheduling.automatic_restart)) {
                None | Some((None | Some(OnHostMaintenance::Migrate), _)) => EventKind::Migration,
                Some((Some(OnHostMaintenance::Terminate), Some(false))) => EventKind::Stop,
                Some((Some(OnHostMaintenance::Terminate), _)) => EventKind::Reboot,
                Some((Some(_), _)) => EventKind::Maintenance,
            };
            let reasons = maintenance.maintenance_reasons.iter().filter_map(MaintenanceReasons::name).join(", ");
            let [starts, starts_by, ends] = [maintenance.window_start_time, maintenance.latest_window_start_time, maintenance.window_end_time].map(|at| at?.parse::<Timestamp>().ok());
            Event { kind, description: Some(reasons).filter(|reasons| !reasons.is_empty()), starts, starts_by, ends, .. }
        });
        Ok(Report {
            host: if status == Some(Status::Repairing) { Health::Impaired { since: None, reason: status_message } } else { Health::Unreported },
            events: Some(announced.into_iter().collect()),
            ..
        })
    }

    async fn key_authority(&self, machine: &Observation<Machine>, key: LoginKey<'_>) -> Result<KeyAuthority, ProviderError> { authority(self, &Machine::current(self, machine).await?, key).await }

    async fn change_key(&self, machine: &Observation<Machine>, change: KeyChange<'_>) -> Result<(), ProviderError> {
        let path = model::Instance::at(self, machine)?;
        let write = async |native: model::Instance| {
            let (KeyChange::Authorize(key) | KeyChange::Revoke(key)) = change;
            let added = match (authority(self, &native, key).await?, change) {
                (KeyAuthority::Shared | KeyAuthority::Account(_), _) => return Err(PROVIDER.refuse(path.name, "the VM uses OS Login, a project key or an expiring SSH key")),
                (KeyAuthority::Machine, KeyChange::Authorize(_)) | (KeyAuthority::Guest, KeyChange::Revoke(_)) => return Ok(Operation::default()),
                (KeyAuthority::Guest, KeyChange::Authorize(_)) => Some(format!("{}:{}", key.user, key.public)),
                (KeyAuthority::Machine, KeyChange::Revoke(_)) => None,
            };
            let mut metadata = native.metadata.unwrap_or_default();
            let present = item(Some(&metadata), SSH_KEYS).unwrap_or_default();
            let keys = present.lines().filter(|line| entry(line, key).is_none()).chain(added.as_deref()).join("\n");
            metadata.items.retain(|item| item.key.as_deref() != Some(SSH_KEYS));
            metadata.items.push(metadata::Items::new().set_key(SSH_KEYS).set_value(keys));
            instances::SetMetadataRequest::new().set_zone(path.place.name()).set_instance(path.name).set_body(metadata).submit(self).await
        };
        let operation = self.revise(machine, write).await?;
        self.finish(&operation, "update the VM SSH keys", self.limits().step).await
    }
}

// --- [LOGINS]

async fn admit(project: &Project, key: LoginKey<'_>) -> Result<Vec<(&'static str, String)>, ProviderError> {
    const OS_LOGIN: &str = "enable-oslogin";
    if item(shared_metadata(project).await?.as_ref(), OS_LOGIN).is_some_and(|value| value.eq_ignore_ascii_case("true") || value == "1") {
        let unnamed = || PROVIDER.refuse(&project.id, Refusal::Unsupported("the project uses OS Login, which takes the SSH key of a Google or service account alone"));
        let account = project.client.account().await?.ok_or_else(unnamed)?;
        let import = project.client.open(OsLoginService::builder()).await?.import_ssh_public_key().set_parent(format!("users/{account}")).set_project_id(&project.id);
        import.set_ssh_public_key(SshPublicKey::new().set_key(key.public)).send().await.map_err(ProviderError::sdk(PROVIDER, "register the SSH key with OS Login"))?;
        Ok(vec![(OS_LOGIN, "TRUE".to_owned())])
    } else {
        Ok(vec![(SSH_KEYS, format!("{}:{}", key.user, key.public)), ("block-project-ssh-keys", "TRUE".to_owned())])
    }
}

async fn authority(project: &Project, instance: &model::Instance, key: LoginKey<'_>) -> Result<KeyAuthority, ProviderError> {
    let effective = instance.resource_status.as_ref().and_then(|status| status.effective_instance_metadata.as_ref());
    let effective = effective.ok_or_else(|| ProviderError::incomplete(PROVIDER, instance.name.as_deref().unwrap_or("a Compute Engine instance")))?;
    let among = |metadata: Option<&Metadata>| item(metadata, SSH_KEYS).into_iter().flat_map(str::lines).filter_map(|line| entry(line, key)).max();
    let own = among(instance.metadata.as_ref()).unwrap_or(KeyAuthority::Guest);
    match (effective.enable_oslogin_metadata_value, effective.block_project_ssh_keys_metadata_value) {
        (Some(true), _) => account_login(project, key.public).await.map(KeyAuthority::Account),
        (_, Some(true)) => Ok(own),
        (..) => Ok(among(shared_metadata(project).await?.as_ref()).map_or(own, |_| KeyAuthority::Shared)),
    }
}

async fn account_login(project: &Project, public_key: &str) -> Result<Option<String>, ProviderError> {
    let Some(account) = project.client.account().await? else { return Ok(None) };
    let answer = project.client.open(OsLoginService::builder()).await?.get_login_profile().set_name(format!("users/{account}")).set_project_id(&project.id).send().await;
    let is_this = |key: &SshPublicKey| key.key.split_whitespace().take(2).eq(public_key.split_whitespace().take(2));
    let profile = optional(answer, "read the OS Login profile")?.filter(|profile| profile.ssh_public_keys.values().any(is_this));
    let logins = profile.into_iter().flat_map(|profile| profile.posix_accounts).filter(|login| login.system_id.is_empty());
    Ok(logins.max_by_key(|login| login.primary).map(|login| login.username))
}

fn entry(line: &str, key: LoginKey<'_>) -> Option<KeyAuthority> {
    let (user, public) = line.split_once(':')?;
    let mut fields = public.split_whitespace();
    let identity: (&str, &str) = fields.next_tuple()?;
    (user == key.user && key.public.split_whitespace().next_tuple() == Some(identity)).then(|| match fields.next() {
        Some("google-ssh") => KeyAuthority::Shared,
        _ => KeyAuthority::Machine,
    })
}

// --- [METADATA]

fn item<'metadata>(metadata: Option<&'metadata Metadata>, key: &str) -> Option<&'metadata str> { metadata?.items.iter().find(|item| item.key.as_deref() == Some(key))?.value.as_deref() }

async fn shared_metadata(project: &Project) -> Result<Option<Metadata>, ProviderError> {
    let answer = project.client.open(client::Projects::builder()).await?.get().set_project(&project.id).send().await;
    answer.map(|native| native.common_instance_metadata).map_err(ProviderError::sdk(PROVIDER, "read the metadata of the project"))
}

// --- [DISKS]

pub(crate) fn id_from_link(link: Option<&str>) -> Option<String> {
    let path = resource_path(link?);
    if path.split('/').any(|part| part == "zones") { last(Some(path)) } else { Some(path.to_owned()) }
}

pub(crate) fn performance(zone: &str, kind: Option<&DiskKind>) -> (Option<String>, Option<i64>, Option<i64>) {
    let count = |rate: Option<NonZero<u32>>| rate.map(|rate| rate.get().into());
    (kind.map(|kind| format!("zones/{zone}/diskTypes/{}", kind.name)), count(kind.and_then(|kind| kind.iops)), count(kind.and_then(|kind| kind.throughput)))
}
