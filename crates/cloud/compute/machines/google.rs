use core::convert::identity;
use core::future::ready;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::HashMap;

use async_trait::async_trait;
use futures::{FutureExt, Stream, StreamExt, TryStreamExt, stream};
use google_cloud_compute_v1::client::Instances;
use google_cloud_compute_v1::model::instance::Status;
use google_cloud_compute_v1::model::{
    self, AccessConfig, AttachedDisk, AttachedDiskInitializeParams, InstancesSetLabelsRequest, InstancesSetMachineTypeRequest, Metadata, access_config, attached_disk, instances_scoped_list, metadata,
};
use google_cloud_gax::error::Error;
use itertools::{Either, Itertools};
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Location as Place, resource_path};
use zirbana_accounts::google::{Project, optional};
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Provider, ProviderError, Refusal, Replay, Scope, Submission, Supplier};

use super::{Change, DiskRetention, Machine, MachineDisk, NetworkInterface, Power, PowerState, Request};
use crate::disks::{check_exclusive, gibibytes};
use crate::hardware::Hardware;
use crate::offers;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Google;

const CONCURRENT_READS: usize = 16;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Launch {
    pub image: String,
    pub network: Option<String>,
    pub subnetwork: Option<String>,
    pub external_ip: bool,
    pub user: String,
}

// --- [REQUESTS] ------------------------------------------------------------------------

macro_rules! submit {
    ($project:expr, $place:expr, $call:expr, $request:expr, $operation:literal) => {
        $crate::machines::google::submit!($project, $place, $call.set_request_id($request.to_string()), $operation)
    };
    ($project:expr, $place:expr, $call:expr, $operation:literal) => {{
        let answer = $call.set_project(&$project.id).send().await;
        answer.map_err(zirbana_accounts::google::write_error($operation)).and_then(|answer| zirbana_accounts::compute_engine::submitted(&$project.id, &$place, answer))
    }};
}

pub(crate) use submit;

pub(crate) fn zone_of<'place>(project: &'place Project, location: &'place Location) -> Result<&'place str, ProviderError> {
    location.zone.as_deref().or(project.location().zone.as_deref()).ok_or_else(|| PROVIDER.refuse(&project.id, "the resource needs a zone"))
}

pub(crate) fn within<'link>(project: &Project, link: &'link str) -> &'link str {
    let path = resource_path(link);
    path.strip_prefix("projects/").and_then(|path| path.split_once('/')).filter(|(owner, _)| *owner == project.id).map_or(path, |(_, path)| path)
}

pub(crate) fn last(link: Option<&str>) -> Option<String> { link?.rsplit('/').next().filter(|name| !name.is_empty()).map(str::to_owned) }

pub(crate) fn placed(link: Option<&str>) -> Location {
    let zone = last(link);
    Location { region: zone.as_deref().and_then(|zone| zone.rsplit_once('-')).map(|(region, _)| region.to_owned()), zone }
}

pub(crate) fn marks(owner: Uuid) -> [(String, String); 1] { [(Owner::KEY.to_owned(), owner.to_string())] }

pub(crate) fn marked(labels: &HashMap<String, String>) -> Option<Owner> { Owner::among(labels.iter().map(|(key, value)| (key.as_str(), value.as_str()))) }

pub(crate) fn named(name: Option<&String>, id: Option<u64>) -> Result<(String, String), ProviderError> {
    name.zip(id).map(|(name, id)| (name.clone(), id.to_string())).ok_or_else(|| ProviderError::incomplete(PROVIDER, name.map_or("a Compute Engine resource", String::as_str)))
}

pub(crate) fn listed<'scope, Held, Row, T, Read>(
    pages: impl Stream<Item = Result<(String, Held), Error>> + Send + 'scope,
    rows: fn(Held) -> (Vec<Row>, Option<String>),
    observe: impl Fn(Row) -> Read + Send + 'scope,
) -> Discovery<'scope, T>
where
    Held: Send + 'scope,
    Row: Send + 'scope,
    T: Send + 'scope,
    Read: Future<Output = Result<Observation<T>, ProviderError>> + Send + 'scope,
{
    let rows = pages.flat_map(move |page| match page {
        Ok((place, held)) => {
            let (rows, warning) = rows(held);
            let unread = warning.map(|reason| Err(ProviderError::unread(place)(ProviderError::sdk(PROVIDER, "list the Compute Engine resources")(reason))));
            stream::iter(rows.into_iter().map(Ok).chain(unread).collect::<Vec<_>>())
        }
        Err(error) => stream::iter(vec![Err(ProviderError::sdk(PROVIDER, "list the Compute Engine resources")(error))]),
    });
    let observed = move |row| match row {
        Ok(row) => observe(row).left_future(),
        Err(error) => ready(Err(error)).right_future(),
    };
    rows.map(observed).buffered(CONCURRENT_READS).boxed()
}

// --- [MACHINES] ------------------------------------------------------------------------

#[async_trait]
impl Supplier<Machine> for Project {
    fn list(&self) -> Discovery<'_, Machine> { machines(self, None) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Machine>>, ProviderError> {
        match &self.location().zone {
            Some(zone) => match native(self, zone, &lookup.name("vm")).await? {
                Some(found) => observe(self, &found).await.map(Some),
                None => Ok(None),
            },
            None => lookup.select(PROVIDER, machines(self, Some(&lookup.name("vm")))).await,
        }
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let launch = request.launch::<Launch>(PROVIDER)?;
        let zone = zone_of(self, self.location())?;
        let network = request.joins(PROVIDER, launch.network.as_deref(), |held| &held.network)?;
        let subnetwork = request.joins(PROVIDER, launch.subnetwork.as_deref(), |held| &held.subnet)?;
        (network.is_some() || subnetwork.is_some()).ok_or_else(|| PROVIDER.refuse(request.name, "an instance needs a network, a subnetwork or a prepared network"))?;
        let name = Lookup::Owner(owner).name("vm").into_owned();
        let interface = model::NetworkInterface::new()
            .set_or_clear_network(network)
            .set_or_clear_subnetwork(subnetwork)
            .set_access_configs(launch.external_ip.then(|| AccessConfig::new().set_type(access_config::Type::OneToOneNat)));
        let kind = request.boot.kind;
        let boot = AttachedDiskInitializeParams::new()
            .set_source_image(&launch.image)
            .set_labels(marks(owner))
            .set_or_clear_disk_size_gb(request.boot.bytes.map(|bytes| gibibytes::<i64>(PROVIDER, bytes)).transpose()?)
            .set_or_clear_disk_type(kind.map(|kind| format!("zones/{zone}/diskTypes/{}", kind.name)))
            .set_or_clear_provisioned_iops(kind.and_then(|kind| kind.iops).map(|count| NonZero::<i64>::from(count).get()))
            .set_or_clear_provisioned_throughput(kind.and_then(|kind| kind.throughput).map(|count| NonZero::<i64>::from(count).get()));
        let metadata = [("ssh-keys", format!("{}:{}", launch.user, request.public_key)), ("block-project-ssh-keys", "TRUE".to_owned())];
        let body = model::Instance::new()
            .set_name(&name)
            .set_description(request.name)
            .set_machine_type(format!("zones/{zone}/machineTypes/{}", request.size.name(PROVIDER)?))
            .set_can_ip_forward(request.network.is_some_and(|held| held.ip_forwarding))
            .set_labels(marks(owner))
            .set_metadata(Metadata::new().set_items(metadata.map(|(key, value)| metadata::Items::new().set_key(key).set_value(value))))
            .set_disks([AttachedDisk::new().set_boot(true).set_auto_delete(false).set_initialize_params(boot)])
            .set_network_interfaces([interface]);
        let call = self.client.open(Instances::builder()).await?.insert().set_zone(zone).set_body(body);
        let operation = submit!(self, Place::Zone(zone.to_owned()), call, owner, "create the Compute Engine instance")?;
        Ok(Submission::new(name, operation))
    }

    async fn mark(&self, found: &Observation<Machine>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (zone, id) = (zone_of(self, &found.location)?, &found.identity.id);
        let held = unchanged(self, zone, found).await?;
        let body = InstancesSetLabelsRequest::new().set_or_clear_label_fingerprint(held.label_fingerprint).set_labels(held.labels.into_iter().chain(marks(owner)));
        let call = self.client.open(Instances::builder()).await?.set_labels().set_zone(zone).set_instance(id).set_body(body);
        submit!(self, Place::Zone(zone.to_owned()), call, owner, "label the Compute Engine instance with its owner").map(Some)
    }

    async fn apply(&self, found: &Observation<Machine>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (zone, id) = (zone_of(self, &found.location)?, &found.identity.id);
        let (client, place) = (self.client.open(Instances::builder()).await?, Place::Zone(zone.to_owned()));
        match change {
            Change::Power(Power::On) => submit!(self, place, client.start().set_zone(zone).set_instance(id), request, "start the Compute Engine instance"),
            Change::Power(stop) => {
                let scratch = unchanged(self, zone, found).await?.disks.iter().any(|disk| disk.r#type == Some(attached_disk::Type::Scratch));
                let call = client.stop().set_zone(zone).set_instance(id).set_or_clear_discard_local_ssd(scratch.then_some(false)).set_no_graceful_shutdown(*stop == Power::Cut);
                submit!(self, place, call, request, "stop the Compute Engine instance")
            }
            Change::Resize(size) => {
                let body = InstancesSetMachineTypeRequest::new().set_machine_type(format!("zones/{zone}/machineTypes/{}", size.name(PROVIDER)?));
                submit!(self, place, client.set_machine_type().set_zone(zone).set_instance(id).set_body(body), request, "resize the Compute Engine instance")
            }
            Change::Retain(disposition) => {
                check_exclusive(self, found, Some(*disposition)).await?;
                let disk = found.observed.disks.iter().find(|disk| disk.retention != disposition.for_disk(disk));
                let (device, wanted) = disk.and_then(|disk| Some((disk.interface.as_deref()?, disposition.for_disk(disk)))).ok_or_else(|| ProviderError::incomplete(PROVIDER, id))?;
                let call = client.set_disk_auto_delete().set_zone(zone).set_instance(id).set_device_name(device).set_auto_delete(wanted == DiskRetention::Delete);
                submit!(self, place, call, Uuid::new_v5(&request, device.as_bytes()), "change the disk's deletion policy")
            }
        }
        .map(Some)
    }

    async fn delete(&self, found: &Observation<Machine>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        check_exclusive(self, found, None).await?;
        let zone = zone_of(self, &found.location)?;
        let call = self.client.open(Instances::builder()).await?.delete().set_zone(zone).set_instance(&found.identity.id);
        submit!(self, Place::Zone(zone.to_owned()), call, request, "delete the Compute Engine instance").map(Some)
    }
}

// --- [INSTANCES]

pub(crate) async fn native(project: &Project, zone: &str, name: &str) -> Result<Option<model::Instance>, ProviderError> {
    let answer = project.client.open(Instances::builder()).await?.get().set_project(&project.id).set_zone(zone).set_instance(name).send().await;
    optional(answer, "read the Compute Engine instance")
}

pub(crate) async fn unchanged(project: &Project, zone: &str, found: &Observation<Machine>) -> Result<model::Instance, ProviderError> {
    let id = &found.identity.id;
    let held = native(project, zone, id).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
    (held.id.map(|number| number.to_string()).as_ref() == Some(&found.identity.immutable)).then_some(held).ok_or_else(|| PROVIDER.refuse(id, Refusal::Replaced))
}

fn machines<'scope>(project: &'scope Project, name: Option<&str>) -> Discovery<'scope, Machine> {
    let filter = name.map(|name| format!("name = {name:?}"));
    let pages = async move {
        let client = project.client.open(Instances::builder()).await?;
        let request = client.aggregated_list().set_project(&project.id).set_or_clear_filter(filter);
        Ok::<_, ProviderError>(listed(
            zirbana_accounts::google::items(request.by_item()),
            |held| {
                let warning = held.warning.filter(|warning| warning.code != Some(instances_scoped_list::warning::Code::NoResultsOnPage));
                (held.instances, warning.and_then(|warning| warning.message))
            },
            async move |native: model::Instance| observe(project, &native).await,
        ))
    };
    pages.into_stream().try_flatten().boxed()
}

async fn observe(project: &Project, native: &model::Instance) -> Result<Observation<Machine>, ProviderError> {
    let (name, immutable) = named(native.name.as_ref(), native.id)?;
    let missing = || ProviderError::incomplete(PROVIDER, &name);
    let location = placed(native.zone.as_deref());
    let size = last(native.machine_type.as_deref()).ok_or_else(missing)?;
    let status = native.status.as_ref().ok_or_else(missing)?;
    let listed = offers::google::machine_type(project, location.zone.as_deref().unwrap_or_default(), &size).await;
    let external = native.network_interfaces.iter().flat_map(|interface| interface.access_configs.iter().chain(&interface.ipv_6_access_configs));
    let external = external.flat_map(|config| config.nat_ip.as_deref().into_iter().chain(config.external_ipv_6.as_deref())).map(Either::Left);
    let internal = native.network_interfaces.iter().flat_map(|interface| interface.network_ip.as_deref().into_iter().chain(interface.ipv_6_address.as_deref())).map(Either::Right);
    let addresses = external.chain(internal).filter(|ip| !ip.as_ref().into_inner().is_empty()).map(|ip| ip.map_either(str::parse::<IpAddr>, str::parse::<IpAddr>).factor_err());
    let addresses = addresses.collect::<Result<Vec<_>, _>>().map_err(ProviderError::sdk(PROVIDER, "decode an instance address"))?;
    let (public, private) = addresses.into_iter().unique().partition_map(identity);
    let unlisted = || PROVIDER.refuse(&size, "the zone lists no such machine type");
    let specification = listed.and_then(|listed| listed.or_else(|| offers::google::custom_machine_type(&size)).ok_or_else(unlisted));
    let hardware = specification.as_ref().map_or_else(Hardware::unknown, offers::google::hardware);
    let gpus = match native.guest_accelerators.as_slice() {
        [] => hardware.gpus,
        cards => cards.iter().try_fold(0_u32, |total, card| total.checked_add(card.accelerator_count?.try_into().ok()?)),
    };
    let vcpus = match native.advanced_machine_features.as_ref().map(|features| (features.visible_core_count, features.threads_per_core)) {
        None | Some((None, None)) => hardware.vcpus,
        Some((cores, threads)) => cores.zip(threads).and_then(|(cores, threads)| u32::try_from(cores.checked_mul(threads)?).ok()).and_then(NonZero::new).map(NonZero::get),
    };
    let disks = native.disks.iter().filter(|disk| disk.r#type != Some(attached_disk::Type::Scratch)).map(|disk| MachineDisk {
        id: last(disk.source.as_deref()),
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
    let interfaces = native.network_interfaces.iter().filter_map(|interface| Some(NetworkInterface { id: interface.name.clone()?, primary: interface.name.as_deref() == Some("nic0") })).collect();
    let observed = Machine { state: status.name().unwrap_or_default().to_owned(), power, size, hardware: Hardware { vcpus, gpus, ..hardware }, disks: disks.collect(), interfaces, public, private };
    let label = native.description.clone().filter(|text| !text.is_empty()).or_else(|| Some(name.clone()));
    Ok(Observation { name: label, location, ..Observation::new(name, immutable, marked(&native.labels), power.is_settled(), observed) })
}
