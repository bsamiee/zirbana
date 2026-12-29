use core::{net::IpAddr, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::{TryStreamExt, future::OptionFuture};
use google_cloud_compute_v1::model::{
    self, AccessConfig, AttachedDisk, AttachedDiskInitializeParams, InstancesSetMachineTypeRequest, MachineType, Metadata, Scheduling, access_config, attached_disk, instances, metadata,
};
use google_cloud_compute_v1::{client, model::instance::Status, model::machine_type::Accelerators, model::scheduling::OnHostMaintenance};
use google_cloud_oslogin_common::model::SshPublicKey;
use google_cloud_oslogin_v1::client::OsLoginService;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Native, Path, current, last, marks, resource_path, zone_of};
use zirbana_accounts::google::{Mutation, Project, items, optional};
use zirbana_accounts::{Kind, MutationBatch, Natives, Observation, Operation, Owner, Provider, ProviderError, Refusal, STEP_LIMIT, Scope, Submission};

use super::{Change, DiskRetention, Machine, MachineDisk, NetworkInterface, Power, PowerState, Request};
use crate::disks::google::{id_from_link, performance};
use crate::disks::{Attachment, Disk, check_exclusive, owned_disks};
use crate::inventory::{KeyAuthority, LoginKey};
use crate::{hardware::Hardware, offers};

// --- [VALUES] --------------------------------------------------------------------------

const OS_LOGIN: &str = "enable-oslogin";
const SSH_KEYS: &str = "ssh-keys";
const BLOCK_PROJECT_KEYS: &str = "block-project-ssh-keys";

pub(crate) const PROVIDER: Provider = Provider::Google;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub image: String,
    pub network: Option<String>,
    pub subnetwork: Option<String>,
    pub external_ip: bool,
    pub user: String,
}

#[derive(Default)]
pub(crate) struct Instances(BTreeMap<String, model::Instance>);

impl Instances {
    pub(crate) async fn read(project: &Project, users: Vec<String>) -> Result<Self, ProviderError> {
        let names = users.iter().filter_map(|user| local_name(project, user)).collect::<BTreeSet<_>>();
        let instances = match Vec::from_iter(names).as_slice() {
            [] => Vec::new(),
            [only] => model::Instance::read(project, model::Instance::path(project, &project.location, only)?).await?.into_iter().collect(),
            _ => {
                let listed = project.client.open(client::Instances::builder()).await?.list().set_project(&project.id).set_zone(zone_of(project, &project.location)?);
                items(listed.by_item()).try_collect().await.map_err(ProviderError::sdk(PROVIDER, "list the Compute Engine instances of the zone"))?
            }
        };
        Ok(Self(instances.into_iter().filter_map(|instance| Some((instance.name.clone()?, instance))).collect()))
    }

    pub(crate) fn attachments(&self, project: &Project, users: &[String], interface_of: impl Fn(&model::Instance) -> Option<String>) -> Vec<Attachment> {
        let attachment = |user: &String| match local_name(project, user) {
            Some(name) => Attachment { machine: name.to_owned(), interface: self.0.get(name).and_then(&interface_of), .. },
            None => Attachment { machine: resource_path(user).to_owned(), .. },
        };
        users.iter().map(attachment).collect()
    }
}

fn local_name<'user>(project: &'user Project, user: &'user str) -> Option<&'user str> {
    let path = model::Instance::path(project, &project.location, user).ok()?;
    (project.location.zone.as_deref() == Some(path.place.name())).then_some(path.name)
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Project> for Machine {
    type Native = model::Instance;

    const ENDPOINT: &'static str = "vm";

    async fn observe(project: &Project, native: model::Instance) -> Result<Observation<Self>, ProviderError> {
        let missing = || ProviderError::incomplete(PROVIDER, native.name.as_deref().unwrap_or("a Compute Engine instance"));
        let size = last(native.machine_type.as_deref()).ok_or_else(missing)?;
        let status = native.status.as_ref().ok_or_else(missing)?;
        let interfaces = &native.network_interfaces;
        let listed = offers::google::machine_type(project, &last(native.zone.as_deref()).unwrap_or_default(), &size).await;
        let unlisted = || PROVIDER.refuse(&size, "the zone lists no such machine type");
        let specification = listed.and_then(|listed| listed.ok_or_else(unlisted));
        let cards = native
            .guest_accelerators
            .iter()
            .map(|card| Accelerators::new().set_or_clear_guest_accelerator_type(last(card.accelerator_type.as_deref())).set_or_clear_guest_accelerator_count(card.accelerator_count));
        let equipped = specification.map(|kind| if kind.accelerators.is_empty() { kind.set_accelerators(cards) } else { kind });
        let hardware = equipped.as_ref().map_or_else(Hardware::unknown, offers::google::hardware);
        let vcpus = match native.advanced_machine_features.as_ref().map(|features| (features.visible_core_count, features.threads_per_core)) {
            None | Some((None, None)) => hardware.vcpus,
            Some((cores, threads)) => cores.zip(threads).and_then(|(cores, threads)| u32::try_from(cores.checked_mul(threads)?).ok()).and_then(NonZero::new).map(NonZero::get),
        };
        let disks = native.disks.iter().filter(|disk| disk.r#type != Some(attached_disk::Type::Scratch)).map(|disk| MachineDisk {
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
        let public = interfaces.iter().flat_map(|held| held.access_configs.iter().chain(&held.ipv_6_access_configs)).flat_map(|config| [&config.nat_ip, &config.external_ipv_6]);
        let private = interfaces.iter().flat_map(|held| [&held.network_ip, &held.ipv_6_address]);
        let observed = Self {
            state: status.name().unwrap_or_default().to_owned(),
            power,
            size: Some(size),
            hardware: Hardware { vcpus, ..hardware },
            disks: disks.collect(),
            ephemeral_data: native.disks.iter().any(|disk| disk.r#type == Some(attached_disk::Type::Scratch)),
            interfaces: interfaces.iter().filter_map(|held| Some(NetworkInterface { id: held.name.clone()?, primary: held.name.as_deref() == Some("nic0") })).collect(),
            public: addresses(public)?,
            private: addresses(private)?,
            ..
        };
        let found = native.observation(power.is_settled(), observed)?;
        Ok(Observation { name: native.description.filter(|text| !text.is_empty()).or(found.name), ..found })
    }

    async fn create(project: &Project, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (launch, zone, size) = (request.launch::<Launch>(PROVIDER)?, zone_of(project, &project.location)?, request.size.name(PROVIDER)?);
        let network = request.resolve_network_reference(PROVIDER, launch.network.as_deref(), |held| &held.network)?;
        let subnetwork = request.resolve_network_reference(PROVIDER, launch.subnetwork.as_deref(), |held| &held.subnet)?;
        (network.is_some() || subnetwork.is_some()).ok_or_else(|| PROVIDER.refuse(request.name, "an instance needs a network, a subnetwork or a prepared network"))?;
        let interface = model::NetworkInterface::new()
            .set_or_clear_network(network)
            .set_or_clear_subnetwork(subnetwork)
            .set_access_configs(launch.external_ip.then(|| AccessConfig::new().set_type(access_config::Type::OneToOneNat)));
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
        let is_pinned = offers::google::machine_type(project, zone, size).await?.is_some_and(|listed| stops_for_maintenance(&listed));
        let login = if uses_os_login(project, None).await? {
            register(project, request.public_key).await?;
            vec![(OS_LOGIN, "TRUE".to_owned())]
        } else {
            vec![(SSH_KEYS, format!("{}:{}", launch.user, request.public_key)), (BLOCK_PROJECT_KEYS, "TRUE".to_owned())]
        };
        let instance = model::Instance::new()
            .set_description(request.name)
            .set_machine_type(format!("zones/{zone}/machineTypes/{size}"))
            .set_or_clear_scheduling(is_pinned.then(|| Scheduling::new().set_on_host_maintenance(OnHostMaintenance::Terminate)))
            .set_can_ip_forward(request.network.is_some_and(|held| held.ip_forwarding))
            .set_labels(marks(owner))
            .set_metadata(Metadata::new().set_items(login.into_iter().chain(once).map(|(key, value)| metadata::Items::new().set_key(key).set_value(value))))
            .set_disks([AttachedDisk::new().set_boot(true).set_auto_delete(false).set_initialize_params(boot)])
            .set_network_interfaces([interface]);
        project.insert::<Self, _>(&request, owner, instance).await
    }

    async fn mark(project: &Project, found: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let disks = owned_disks(project, found).await?;
        let marking = disks.iter().map(|disk| mark_disk(project, disk, owner)).collect::<Vec<_>>();
        let marked = MutationBatch::default().then_each(marking).await?;
        marked.then([Natives::<model::Instance>::tag(project, <Self as Kind<Project>>::ENDPOINT, found, owner)]).await.map(|sent| sent.operation)
    }

    async fn apply(project: &Project, found: &Observation<Self>, change: &Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let path = model::Instance::at(project, found)?;
        let zone = path.place.name();
        let name = path.name;
        match change {
            Change::Power(_) if found.observed.power == PowerState::Suspended => instances::ResumeRequest::new().set_zone(zone).set_instance(name).submit(project).await,
            Change::Power(Power::On) => instances::StartRequest::new().set_zone(zone).set_instance(name).submit(project).await,
            Change::Power(stop) => {
                let call = instances::StopRequest::new().set_zone(zone).set_instance(name).set_discard_local_ssd(true);
                call.set_no_graceful_shutdown(*stop == Power::Cut).submit(project).await
            }
            Change::Resize(size) => {
                let body = InstancesSetMachineTypeRequest::new().set_machine_type(format!("zones/{zone}/machineTypes/{}", size.name(PROVIDER)?));
                instances::SetMachineTypeRequest::new().set_zone(zone).set_instance(name).set_body(body).submit(project).await
            }
            Change::Retain(disposition) => {
                check_exclusive(project, found, Some(*disposition)).await?;
                let changed = found.observed.disks.iter().filter(|disk| disk.retention != disposition.for_disk(disk));
                let changes = changed.map(|disk| retain(project, path, disk, disposition.for_disk(disk))).collect::<Vec<_>>();
                return MutationBatch::default().then_each(changes).await.map(|sent| sent.operation);
            }
        }
        .map(Some)
    }

    async fn check_removal(project: &Project, found: &Observation<Self>) -> Result<(), ProviderError> { check_exclusive(project, found, None).await }
}

async fn retain(project: &Project, path: Path<'_>, disk: &MachineDisk, retention: DiskRetention) -> Result<Option<Operation>, ProviderError> {
    let device = disk.interface.as_deref().ok_or_else(|| ProviderError::incomplete(PROVIDER, path.name))?;
    let call = instances::SetDiskAutoDeleteRequest::new().set_zone(path.place.name()).set_instance(path.name).set_device_name(device);
    let sent = call.set_auto_delete(retention == DiskRetention::Delete).submit(project).await?;
    project.finish(Some(&sent), "change what happens to the disk of the instance", STEP_LIMIT).await.map(|()| None)
}

async fn mark_disk(project: &Project, disk: &Observation<Disk>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
    let sent = <Disk as Kind<Project>>::mark(project, disk, owner).await?;
    project.finish(sent.as_ref(), "mark the disk of the instance", STEP_LIMIT).await.map(|()| None)
}

// --- [LOGIN]

pub(crate) async fn user(project: &Project, machine: &Observation<Machine>, public_key: &str) -> Result<Option<String>, ProviderError> {
    let (_, instance) = current::<model::Instance, _>(project, machine).await?;
    let is_governed = uses_os_login(project, instance.metadata.as_ref()).await?;
    let Some(account) = OptionFuture::from(is_governed.then(|| project.client.account())).await.transpose()?.flatten() else { return Ok(None) };
    let found = project.client.open(OsLoginService::builder()).await?.get_login_profile().set_name(format!("users/{account}")).set_project_id(&project.id).send().await;
    let is_this = |held: &SshPublicKey| held.key.split_whitespace().take(2).eq(public_key.split_whitespace().take(2));
    let profile = optional(found, "read the OS Login profile")?.filter(|profile| profile.ssh_public_keys.values().any(is_this));
    let logins = profile.into_iter().flat_map(|profile| profile.posix_accounts).filter(|login| login.system_id.is_empty());
    Ok(logins.max_by_key(|login| login.primary).map(|login| login.username))
}

pub(crate) async fn key_authority(project: &Project, machine: &Observation<Machine>, key: LoginKey<'_>) -> Result<KeyAuthority, ProviderError> {
    let (_, instance) = current::<model::Instance, _>(project, machine).await?;
    authority(project, instance.metadata.as_ref(), key).await
}

pub(crate) async fn place_key(project: &Project, machine: &Observation<Machine>, key: LoginKey<'_>, present: bool) -> Result<(), ProviderError> {
    let (path, instance) = current::<model::Instance, _>(project, machine).await?;
    let mut held = instance.metadata.unwrap_or_default();
    let keys = metadata_value(Some(&held), SSH_KEYS).unwrap_or_default();
    match (authority(project, Some(&held), key).await?, present) {
        (KeyAuthority::Shared, _) => Err(PROVIDER.refuse(path.name, "the VM uses OS Login, a project key or an expiring SSH key")),
        (KeyAuthority::Machine, true) | (KeyAuthority::Guest, false) => Ok(()),
        (KeyAuthority::Guest, true) | (KeyAuthority::Machine, false) => {
            let placed = present.then(|| format!("{}:{}", key.user, key.public));
            let retained = keys.lines().filter(|line| key_entry(line, key).is_none()).chain(placed.as_deref()).join("\n");
            held.items.retain(|item| item.key.as_deref() != Some(SSH_KEYS));
            held.items.push(metadata::Items::new().set_key(SSH_KEYS).set_value(retained));
            let operation = instances::SetMetadataRequest::new().set_zone(path.place.name()).set_instance(path.name).set_body(held).submit(project).await?;
            project.finish(Some(&operation), "update the VM SSH keys", STEP_LIMIT).await
        }
    }
}

fn metadata_value<'held>(metadata: Option<&'held Metadata>, key: &str) -> Option<&'held str> { metadata?.items.iter().find(|item| item.key.as_deref() == Some(key))?.value.as_deref() }

async fn authority(project: &Project, local: Option<&Metadata>, key: LoginKey<'_>) -> Result<KeyAuthority, ProviderError> {
    let inherits = !metadata_value(local, BLOCK_PROJECT_KEYS).is_some_and(enabled);
    let login = metadata_value(local, OS_LOGIN).map(enabled);
    let instance =
        metadata_value(local, SSH_KEYS).into_iter().flat_map(str::lines).filter_map(|line| key_entry(line, key)).max_by_key(|owner| *owner == KeyAuthority::Shared).unwrap_or(KeyAuthority::Guest);
    let shared = match (login, instance) {
        (Some(true), _) | (_, KeyAuthority::Shared) => return Ok(KeyAuthority::Shared),
        (Some(false), _) if !inherits => return Ok(instance),
        _ => shared_metadata(project).await?,
    };
    let inherited_login = metadata_value(shared.as_ref(), OS_LOGIN).filter(|_| login.is_none());
    let inherited_keys = metadata_value(shared.as_ref(), SSH_KEYS).filter(|_| inherits);
    Ok(match (inherited_login, inherited_keys) {
        (Some(setting), _) if enabled(setting) => KeyAuthority::Shared,
        (_, Some(keys)) if keys.lines().any(|line| key_entry(line, key).is_some()) => KeyAuthority::Shared,
        _ => instance,
    })
}

fn enabled(value: &str) -> bool { value.eq_ignore_ascii_case("true") || value == "1" }

fn key_entry(line: &str, key: LoginKey<'_>) -> Option<KeyAuthority> {
    let (user, public) = line.split_once(':')?;
    let mut fields = public.split_whitespace();
    let identity: (&str, &str) = fields.next_tuple()?;
    (user == key.user && key.public.split_whitespace().next_tuple() == Some(identity)).then(|| match fields.next() {
        Some("google-ssh") => KeyAuthority::Shared,
        _ => KeyAuthority::Machine,
    })
}

async fn shared_metadata(project: &Project) -> Result<Option<Metadata>, ProviderError> {
    let found = project.client.open(client::Projects::builder()).await?.get().set_project(&project.id).send().await;
    found.map(|native| native.common_instance_metadata).map_err(ProviderError::sdk(PROVIDER, "read the metadata of the project"))
}

async fn register(project: &Project, public_key: &str) -> Result<(), ProviderError> {
    let unnamed = || PROVIDER.refuse(&project.id, Refusal::Unsupported("the project uses OS Login, which takes the SSH key of a Google or service account alone"));
    let account = project.client.account().await?.ok_or_else(unnamed)?;
    let import = project.client.open(OsLoginService::builder()).await?.import_ssh_public_key().set_parent(format!("users/{account}")).set_project_id(&project.id);
    import.set_ssh_public_key(SshPublicKey::new().set_key(public_key)).send().await.map(drop).map_err(ProviderError::sdk(PROVIDER, "register the SSH key with OS Login"))
}

async fn uses_os_login(project: &Project, instance: Option<&Metadata>) -> Result<bool, ProviderError> {
    match metadata_value(instance, OS_LOGIN) {
        Some(value) => Ok(enabled(value)),
        None => Ok(metadata_value(shared_metadata(project).await?.as_ref(), OS_LOGIN).is_some_and(enabled)),
    }
}

// --- [HARDWARE]

fn stops_for_maintenance(kind: &MachineType) -> bool {
    let name = kind.name.as_deref().unwrap_or_default();
    let migrated = if name.starts_with("z3-") { 18_000 } else { 42_000 };
    !kind.accelerators.is_empty() || name.starts_with("h4d-") || name.ends_with("-metal") || offers::google::bundled_gibibytes(kind) > Some(migrated)
}

fn addresses<'text>(held: impl Iterator<Item = &'text Option<String>>) -> Result<Vec<IpAddr>, ProviderError> {
    held.flatten().filter(|ip| !ip.is_empty()).unique().map(|ip| ip.parse()).collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "decode an instance address"))
}
