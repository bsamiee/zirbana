use core::{net::IpAddr, num::NonZero};
use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::TryStreamExt;
use futures::future::{OptionFuture, join_all};
use google_cloud_compute_v1::model::{
    self, AccessConfig, AttachedDisk, AttachedDiskInitializeParams, InstancesSetMachineTypeRequest, MachineType, Metadata, Scheduling, UpcomingMaintenance, access_config, attached_disk, instances,
    metadata,
};
use google_cloud_compute_v1::{
    client, model::instance::Status, model::machine_type::Accelerators, model::network_interface::StackType, model::scheduling::OnHostMaintenance, model::upcoming_maintenance::MaintenanceReasons,
};
use google_cloud_oslogin_common::model::SshPublicKey;
use google_cloud_oslogin_v1::client::OsLoginService;
use itertools::Itertools;
use jiff::Timestamp;
use uuid::Uuid;
use zirbana_accounts::google::compute_engine::{self, NAME_PREFIX, Native, Path, current, last, marks, resource_path, zone_of};
use zirbana_accounts::google::{Mutation, Project, items, optional};
use zirbana_accounts::{Guarantees, Idempotency, Kind, Location, MutationBatch, Natives, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Submission};

use super::{AddressScope, AttachedDisks, Change, DiskRetention, Lifecycle, LocalStorage, Machine, MachineDisk, NetworkInterface, Power, PowerState, Recovery, Request};
use crate::hardware::{self, DiskKind, Hardware};
use crate::health::{Event, EventKind, Health, Monitor, Report};
use crate::logins::{KeyAuthority, KeyChange, LoginKey, Logins};
use crate::orders::Orders;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Google;

pub(crate) const EXTERNAL_IPV6: &str = "External IPv6";

const OS_LOGIN: &str = "enable-oslogin";
const SSH_KEYS: &str = "ssh-keys";
const BLOCK_PROJECT_KEYS: &str = "block-project-ssh-keys";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub image: String,
    pub network: Option<String>,
    pub subnetwork: Option<String>,
    pub external_ip: bool,
    pub user: String,
}

pub(crate) struct AttachedInstance<'read> {
    pub machine: String,
    pub location: Option<Location>,
    pub instance: Option<&'read model::Instance>,
}

#[derive(Default)]
pub(crate) struct Instances(BTreeMap<[String; 2], model::Instance>);

impl Instances {
    pub(crate) async fn read(project: &Project, users: Vec<String>) -> Result<Self, ProviderError> {
        let zones = users.iter().filter_map(|user| instance(project, user)).unique().into_group_map();
        let reads = zones.into_iter().map(async |(zone, names)| {
            let instances = match names.as_slice() {
                [only] => Vec::from_iter(model::Instance::read(project, Path { place: compute_engine::Location::Zone(zone), name: only }).await?),
                _ => {
                    let listed = project.client.open(client::Instances::builder()).await?.list().set_project(&project.id).set_zone(zone);
                    items(listed.by_item()).try_collect().await.map_err(ProviderError::sdk(PROVIDER, "list the Compute Engine instances of the zone"))?
                }
            };
            Ok::<_, ProviderError>(instances.into_iter().filter_map(|instance| Some(([zone.to_owned(), instance.name.clone()?], instance))).collect::<Vec<_>>())
        });
        join_all(reads).await.into_iter().flatten_ok().collect::<Result<_, _>>().map(Self)
    }

    pub(crate) fn attached<'read>(&'read self, project: &'read Project, users: &'read [String]) -> impl Iterator<Item = AttachedInstance<'read>> {
        users.iter().map(move |user| match instance(project, user) {
            Some((zone, name)) => {
                let location = Location { region: None, zone: Some(zone.to_owned()) };
                AttachedInstance {
                    machine: name.to_owned(),
                    location: Some(Location { region: location.region(PROVIDER).map(str::to_owned), ..location }),
                    instance: self.0.get(&[zone, name].map(str::to_owned)),
                }
            }
            None => AttachedInstance { machine: resource_path(user).to_owned(), location: None, instance: None },
        })
    }
}

fn instance<'user>(project: &'user Project, user: &'user str) -> Option<(&'user str, &'user str)> {
    let path = model::Instance::path(project, &project.location, user).ok()?;
    Some((path.place.name(), path.name))
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Project> for Machine {
    type Native = model::Instance;

    const ENDPOINT: &'static str = "vm";
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    async fn observe(project: &Project, native: model::Instance) -> Result<Observation<Self>, ProviderError> {
        let missing = || ProviderError::incomplete(PROVIDER, native.name.as_deref().unwrap_or("a Compute Engine instance"));
        let size = last(native.machine_type.as_deref()).ok_or_else(missing)?;
        let status = native.status.as_ref().ok_or_else(missing)?;
        let interfaces = &native.network_interfaces;
        let listed = hardware::google::machine_type(project, &last(native.zone.as_deref()).unwrap_or_default(), &size).await;
        let unlisted = || PROVIDER.refuse(&size, "the zone lists no such machine type");
        let specification = listed.and_then(|listed| listed.ok_or_else(unlisted));
        let cards = native
            .guest_accelerators
            .iter()
            .map(|card| Accelerators::new().set_or_clear_guest_accelerator_type(last(card.accelerator_type.as_deref())).set_or_clear_guest_accelerator_count(card.accelerator_count));
        let equipped = specification.map(|kind| if kind.accelerators.is_empty() { kind.set_accelerators(cards) } else { kind });
        let hardware = equipped.as_ref().map_or_else(Hardware::unknown, hardware::google::hardware);
        let vcpus = match native.advanced_machine_features.as_ref().map(|features| (features.visible_core_count, features.threads_per_core)) {
            None | Some((None, None)) => hardware.vcpus,
            Some((cores, threads)) => cores.zip(threads).and_then(|(cores, threads)| u32::try_from(cores.checked_mul(threads)?).ok()).and_then(NonZero::new).map(NonZero::get),
        };
        let (local, attached): (Vec<_>, Vec<_>) = native.disks.iter().partition(|disk| disk.r#type == Some(attached_disk::Type::Scratch));
        let disks = attached.into_iter().map(|disk| MachineDisk {
            id: id_from_link(disk.source.as_deref()),
            interface: disk.device_name.clone(),
            retention: if disk.auto_delete == Some(true) { DiskRetention::Delete } else { DiskRetention::Retain },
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
            hardware: Hardware { vcpus, ..hardware },
            disks: disks.collect(),
            interfaces: interfaces.iter().filter_map(|interface| interface.name.as_deref()).map(|name| NetworkInterface { id: name.to_owned(), primary: name == "nic0" }).collect(),
            public: addresses(public)?,
            private: addresses(private)?,
            ..
        };
        let observation = native.observation(power.is_settled(), machine)?;
        Ok(Observation { name: native.description.filter(|text| !text.is_empty()).or(observation.name), ..observation })
    }

    async fn create(project: &Project, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (launch, zone, size) = (request.launch::<Launch>(PROVIDER)?, zone_of(project, &project.location)?, request.size.name(PROVIDER)?);
        let network = request.resolve_network_reference(PROVIDER, launch.network.as_deref(), |network| &network.network)?;
        let subnetwork = request.resolve_network_reference(PROVIDER, launch.subnetwork.as_deref(), |network| &network.subnet)?;
        (network.is_some() || subnetwork.is_some()).ok_or_else(|| PROVIDER.refuse(request.name, "an instance needs a network, a subnetwork or a prepared network"))?;
        let ipv6 = request.network.and_then(|network| network.ipv6);
        let interface = model::NetworkInterface::new()
            .set_or_clear_network(network)
            .set_or_clear_subnetwork(subnetwork)
            .set_access_configs(launch.external_ip.then(|| AccessConfig::new().set_type(access_config::Type::OneToOneNat)))
            .set_or_clear_stack_type(ipv6.map(|_| StackType::Ipv4Ipv6))
            .set_ipv_6_access_configs((ipv6 == Some(AddressScope::Public)).then(|| AccessConfig::new().set_type(access_config::Type::DirectIpv6).set_name(EXTERNAL_IPV6)));
        let (kind, iops, throughput) = performance(zone, request.boot.kind);
        let image = if launch.image.contains('/') { launch.image.clone() } else { format!("global/images/{}", launch.image) };
        let boot = AttachedDiskInitializeParams::new()
            .set_source_image(image)
            .set_labels(marks(owner))
            .set_or_clear_disk_size_gb(request.boot.bytes.map(|bytes| PROVIDER.gibibytes::<i64>(bytes)).transpose()?)
            .set_or_clear_disk_type(kind)
            .set_or_clear_provisioned_iops(iops)
            .set_or_clear_provisioned_throughput(throughput);
        let done = format!("/var/lib/{}", Owner::name("ssh-port", owner));
        let once = request.ssh_port_script().map(|script| ("startup-script", format!("test -e {done} || {{\n{script}\ntouch {done}\n}}")));
        let is_pinned = hardware::google::machine_type(project, zone, size).await?.is_some_and(|listed| stops_for_maintenance(&listed));
        let login = admit(project, LoginKey { user: &launch.user, public: request.public_key }).await?;
        let instance = model::Instance::new()
            .set_description(request.name)
            .set_machine_type(format!("zones/{zone}/machineTypes/{size}"))
            .set_or_clear_scheduling(is_pinned.then(|| Scheduling::new().set_on_host_maintenance(OnHostMaintenance::Terminate)))
            .set_can_ip_forward(request.network.is_some_and(|network| network.ip_forwarding))
            .set_labels(marks(owner))
            .set_metadata(Metadata::new().set_items(login.into_iter().chain(once).map(|(key, value)| metadata::Items::new().set_key(key).set_value(value))))
            .set_disks([AttachedDisk::new().set_boot(true).set_auto_delete(false).set_initialize_params(boot)])
            .set_network_interfaces([interface]);
        project.insert::<Self, _>(&request, owner, instance).await
    }

    async fn mark(project: &Project, machine: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let disks = project.owned_disks(machine).await?;
        let marking = disks.iter().map(|disk| mark_disk(project, disk, owner)).collect::<Vec<_>>();
        let marked = MutationBatch::default().then_each(marking).await?;
        marked.then([Natives::<model::Instance>::tag(project, <Self as Kind<Project>>::ENDPOINT, machine, owner)]).await.map(|sent| sent.operation)
    }

    async fn apply(project: &Project, machine: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let path = model::Instance::at(project, machine)?;
        let (zone, name) = (path.place.name(), path.name);
        let sent = match (change, machine.observed.power) {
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
                project.check_exclusive(machine, Some(*disposition)).await?;
                let Some(disk) = machine.observed.disks.iter().find(|disk| disk.retention != disposition.for_disk(disk)) else { return Ok(None) };
                let device = disk.interface.as_deref().ok_or_else(|| ProviderError::incomplete(PROVIDER, name))?;
                let call = instances::SetDiskAutoDeleteRequest::new().set_zone(zone).set_instance(name).set_device_name(device);
                call.set_auto_delete(disposition.for_disk(disk) == DiskRetention::Delete).submit(project).await
            }
        };
        sent.map(Some)
    }

    async fn check_removal(project: &Project, machine: &Observation<Self>) -> Result<(), ProviderError> { project.check_exclusive(machine, None).await }
}

async fn mark_disk(project: &Project, disk: &Observation<()>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
    let sent = Natives::<model::Disk>::tag(project, NAME_PREFIX, disk, owner).await?;
    project.finish(sent.as_ref(), "mark the disk of the instance", project.limits().step).await.map(|()| None)
}

impl Orders<Machine> for Project {}

// --- [LOGINS]

#[async_trait]
impl Logins<Machine> for Project {
    async fn user(&self, machine: &Observation<Machine>, public_key: &str) -> Result<Option<String>, ProviderError> {
        let (_, instance) = current::<model::Instance, _>(self, machine).await?;
        let is_governed = uses_os_login(self, instance.metadata.as_ref()).await?;
        let Some(account) = OptionFuture::from(is_governed.then(|| self.client.account())).await.transpose()?.flatten() else { return Ok(None) };
        let answer = self.client.open(OsLoginService::builder()).await?.get_login_profile().set_name(format!("users/{account}")).set_project_id(&self.id).send().await;
        let is_this = |key: &SshPublicKey| key.key.split_whitespace().take(2).eq(public_key.split_whitespace().take(2));
        let profile = optional(answer, "read the OS Login profile")?.filter(|profile| profile.ssh_public_keys.values().any(is_this));
        let logins = profile.into_iter().flat_map(|profile| profile.posix_accounts).filter(|login| login.system_id.is_empty());
        Ok(logins.max_by_key(|login| login.primary).map(|login| login.username))
    }

    async fn key_authority(&self, machine: &Observation<Machine>, key: LoginKey<'_>) -> Result<KeyAuthority, ProviderError> {
        let (_, instance) = current::<model::Instance, _>(self, machine).await?;
        authority(self, instance.metadata.as_ref(), key).await
    }

    async fn change_key(&self, machine: &Observation<Machine>, change: KeyChange<'_>) -> Result<(), ProviderError> {
        let (path, instance) = current::<model::Instance, _>(self, machine).await?;
        let mut metadata = instance.metadata.unwrap_or_default();
        let (KeyChange::Authorize(key) | KeyChange::Revoke(key)) = change;
        let added = match (authority(self, Some(&metadata), key).await?, change) {
            (KeyAuthority::Shared, _) => return Err(PROVIDER.refuse(path.name, "the VM uses OS Login, a project key or an expiring SSH key")),
            (KeyAuthority::Machine, KeyChange::Authorize(_)) | (KeyAuthority::Guest, KeyChange::Revoke(_)) => return Ok(()),
            (KeyAuthority::Guest, KeyChange::Authorize(_)) => Some(format!("{}:{}", key.user, key.public)),
            (KeyAuthority::Machine, KeyChange::Revoke(_)) => None,
        };
        let present = item(Some(&metadata), SSH_KEYS).unwrap_or_default();
        let keys = present.lines().filter(|line| entry(line, key).is_none()).chain(added.as_deref()).join("\n");
        metadata.items.retain(|item| item.key.as_deref() != Some(SSH_KEYS));
        metadata.items.push(metadata::Items::new().set_key(SSH_KEYS).set_value(keys));
        let operation = instances::SetMetadataRequest::new().set_zone(path.place.name()).set_instance(path.name).set_body(metadata).submit(self).await?;
        self.finish(Some(&operation), "update the VM SSH keys", self.limits().step).await
    }
}

async fn admit(project: &Project, key: LoginKey<'_>) -> Result<Vec<(&'static str, String)>, ProviderError> {
    if uses_os_login(project, None).await? {
        let unnamed = || PROVIDER.refuse(&project.id, Refusal::Unsupported("the project uses OS Login, which takes the SSH key of a Google or service account alone"));
        let account = project.client.account().await?.ok_or_else(unnamed)?;
        let import = project.client.open(OsLoginService::builder()).await?.import_ssh_public_key().set_parent(format!("users/{account}")).set_project_id(&project.id);
        import.set_ssh_public_key(SshPublicKey::new().set_key(key.public)).send().await.map_err(ProviderError::sdk(PROVIDER, "register the SSH key with OS Login"))?;
        Ok(vec![(OS_LOGIN, "TRUE".to_owned())])
    } else {
        Ok(vec![(SSH_KEYS, format!("{}:{}", key.user, key.public)), (BLOCK_PROJECT_KEYS, "TRUE".to_owned())])
    }
}

async fn authority(project: &Project, local: Option<&Metadata>, key: LoginKey<'_>) -> Result<KeyAuthority, ProviderError> {
    let inherits = !item(local, BLOCK_PROJECT_KEYS).is_some_and(is_enabled);
    let login = item(local, OS_LOGIN).map(is_enabled);
    let entries = item(local, SSH_KEYS).into_iter().flat_map(str::lines).filter_map(|line| entry(line, key));
    let instance = entries.max_by_key(|authority| *authority == KeyAuthority::Shared).unwrap_or(KeyAuthority::Guest);
    let shared = match (login, instance) {
        (Some(true), _) | (_, KeyAuthority::Shared) => return Ok(KeyAuthority::Shared),
        (Some(false), _) if !inherits => return Ok(instance),
        _ => shared_metadata(project).await?,
    };
    let is_governed = login.is_none() && item(shared.as_ref(), OS_LOGIN).is_some_and(is_enabled);
    let is_inherited = inherits && item(shared.as_ref(), SSH_KEYS).is_some_and(|keys| keys.lines().any(|line| entry(line, key).is_some()));
    Ok(if is_governed || is_inherited { KeyAuthority::Shared } else { instance })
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

fn is_enabled(value: &str) -> bool { value.eq_ignore_ascii_case("true") || value == "1" }

async fn uses_os_login(project: &Project, instance: Option<&Metadata>) -> Result<bool, ProviderError> {
    match item(instance, OS_LOGIN) {
        Some(setting) => Ok(is_enabled(setting)),
        None => Ok(item(shared_metadata(project).await?.as_ref(), OS_LOGIN).is_some_and(is_enabled)),
    }
}

async fn shared_metadata(project: &Project) -> Result<Option<Metadata>, ProviderError> {
    let answer = project.client.open(client::Projects::builder()).await?.get().set_project(&project.id).send().await;
    answer.map(|native| native.common_instance_metadata).map_err(ProviderError::sdk(PROVIDER, "read the metadata of the project"))
}

// --- [HEALTH]

#[async_trait]
impl Monitor<Machine> for Project {
    async fn health(&self, machine: &Observation<Machine>) -> Result<Report, ProviderError> {
        let (_, model::Instance { status, status_message, resource_status, scheduling, .. }) = current::<model::Instance, _>(self, machine).await?;
        let maintenance = resource_status.and_then(|status| status.upcoming_maintenance);
        Ok(Report {
            host: if status == Some(Status::Repairing) { Health::Impaired { since: None, reason: status_message } } else { Health::Unreported },
            events: Some(maintenance.into_iter().map(|maintenance| announced(maintenance, scheduling.as_ref())).collect()),
            ..
        })
    }
}

fn announced(maintenance: UpcomingMaintenance, scheduling: Option<&Scheduling>) -> Event {
    let kind = match scheduling.map(|scheduling| (scheduling.on_host_maintenance.as_ref(), scheduling.automatic_restart)) {
        None | Some((None | Some(OnHostMaintenance::Migrate), _)) => EventKind::Migration,
        Some((Some(OnHostMaintenance::Terminate), Some(false))) => EventKind::Stop,
        Some((Some(OnHostMaintenance::Terminate), _)) => EventKind::Reboot,
        Some((Some(_), _)) => EventKind::Maintenance,
    };
    let reasons = maintenance.maintenance_reasons.iter().filter_map(MaintenanceReasons::name).join(", ");
    let [starts, starts_by, ends] = [maintenance.window_start_time, maintenance.latest_window_start_time, maintenance.window_end_time].map(|at| at?.parse::<Timestamp>().ok());
    Event { kind, description: Some(reasons).filter(|reasons| !reasons.is_empty()), starts, starts_by, ends, .. }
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

// --- [HARDWARE]

fn stops_for_maintenance(kind: &MachineType) -> bool {
    let name = kind.name.as_deref().unwrap_or_default();
    let migrated = if name.starts_with("z3-") { 18_000 } else { 42_000 };
    !kind.accelerators.is_empty() || name.starts_with("h4d-") || name.ends_with("-metal") || hardware::google::bundled_gibibytes(kind) > Some(migrated)
}

fn addresses<'text>(texts: impl Iterator<Item = &'text Option<String>>) -> Result<Vec<IpAddr>, ProviderError> {
    texts.flatten().filter(|ip| !ip.is_empty()).unique().map(|ip| ip.parse()).collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "decode an instance address"))
}
