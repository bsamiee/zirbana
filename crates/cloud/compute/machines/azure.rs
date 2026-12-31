use core::{iter, num::NonZero};
use std::collections::BTreeMap;

use async_trait::async_trait;
use azure_core::{base64, http::Url};
use bytesize::GIB;
use futures::TryStreamExt;
use futures::future::{OptionFuture, join, join_all, join3};
use jiff::Timestamp;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{COMPUTE_API, DeleteOption, InterfaceSettings, NetworkProfile, Reference, Resource, ResourceId, ResourceIndex, ResourceType, Subscription, VIRTUAL_MACHINES};
use zirbana_accounts::{Condition, Guarantees, Idempotency, Kind, Mutations, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Scope, Submission};

use self::interfaces::{Interfaces, check_interface, network};
use super::{Change, DiskRetention, Lifecycle, LocalStorage, Machine, MachineDisk, NetworkInterface, Power, PowerState, Request};
use crate::accounts::{Compute, Suppliers};
use crate::disks;
use crate::hardware::azure::{ResourceSku, sku};
use crate::hardware::{DiskKind, Hardware, machine_types};
use crate::health::{Event, EventKind, Health, Report};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod interfaces;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Azure;

pub(crate) const IMAGES: ResourceType = ResourceType { name: "images", ..VIRTUAL_MACHINES };
const IMAGE_DEFINITIONS: ResourceType = ResourceType { name: "galleries/images", version: "2025-12-03", ..VIRTUAL_MACHINES };
const IMAGE_VERSIONS: ResourceType = ResourceType { name: "galleries/images/versions", ..IMAGE_DEFINITIONS };

pub(crate) const DISKS: ResourceType = ResourceType { name: "disks", version: "2026-03-02", ..VIRTUAL_MACHINES };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub image: Image,
    pub network_interface: Option<String>,
    pub private: bool,
    pub security: Option<Security> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    Standard,
    TrustedLaunch { secure_boot: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Image {
    Id(String),
    Marketplace { publisher: String, offer: String, sku: String, version: String },
}

impl Image {
    pub(crate) async fn boot(&self, subscription: &Subscription) -> Result<BootImage, ProviderError> {
        let read = async || {
            let parts = self.parts(subscription).await?.into_iter().map(|part| (part.plan, part.os_disk_image.or_else(|| part.storage_profile?.disk)));
            let (plans, disks): (Vec<_>, Vec<_>) = parts.unzip();
            let ImageDisk { bytes, gibibytes, kind } = disks.into_iter().flatten().next().unwrap_or_default();
            let gibibytes = gibibytes.or_else(|| Some(bytes? / GIB));
            Ok(BootImage { plan: plans.into_iter().flatten().next(), bytes: gibibytes.and_then(|gibibytes| NonZero::new(gibibytes.checked_mul(GIB)?)), kind })
        };
        subscription.client.cache.get(&format!("{self:?}"), read).await
    }

    async fn parts(&self, subscription: &Subscription) -> Result<Vec<ImageProperties>, ProviderError> {
        let client = &subscription.client;
        let parts = match self {
            Self::Id(id) => {
                let id = id.as_str();
                let holder = id.split('/').nth(2).map_or_else(|| subscription.clone(), |holder| subscription.with_id(holder));
                let definition = ResourceId::parse(id).and_then(|version| version.parent("images", "versions")).unwrap_or(id);
                let paths = [(IMAGES, id), (IMAGE_VERSIONS, id), (IMAGE_DEFINITIONS, definition)].into_iter().filter(|(_, path)| path.starts_with('/'));
                let urls = paths.filter_map(|(kind, path)| holder.url(kind, path).ok());
                let parts = join_all(urls.map(async |url| client.find::<Resource<ImageProperties>>(&url).await)).await;
                parts.into_iter().filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?
            }
            Self::Marketplace { publisher, offer, sku, version } => {
                let region = subscription.region()?;
                let versions: [&str; _] = ["providers", VIRTUAL_MACHINES.namespace, "locations", region, "publishers", publisher, "artifacttypes", "vmimage", "offers", offer, "skus", sku, "versions"];
                if version == "latest" {
                    let newest = queried(subscription.resource_url(versions, COMPUTE_API)?, [("$expand", "properties"), ("$top", "1"), ("$orderby", "name desc")]);
                    client.find::<Vec<Resource<ImageProperties>>>(&newest).await?.unwrap_or_default()
                } else {
                    Vec::from_iter(client.find::<Resource<ImageProperties>>(&subscription.resource_url(versions.into_iter().chain([version.as_str()]), COMPUTE_API)?).await?)
                }
            }
        };
        Ok(parts.into_iter().filter_map(|part| part.properties).collect())
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct BootImage {
    pub plan: Option<Value>,
    pub bytes: Option<NonZero<u64>>,
    pub kind: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImageProperties {
    #[serde(alias = "purchasePlan")]
    plan: Option<Value>,
    os_disk_image: Option<ImageDisk>,
    storage_profile: Option<ImageStorage>,
}

#[derive(Deserialize)]
struct ImageStorage {
    #[serde(rename = "osDisk", alias = "osDiskImage")]
    disk: Option<ImageDisk>,
}

#[derive(Default, Deserialize)]
struct ImageDisk {
    #[serde(rename = "sizeInBytes")]
    bytes: Option<u64>,
    #[serde(rename = "diskSizeGB", alias = "sizeInGB")]
    gibibytes: Option<u64>,
    #[serde(rename = "storageAccountType")]
    kind: Option<String>,
}

// --- [SERVERS]

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VirtualMachine {
    vm_id: Option<String>,
    #[serde(default)]
    pub(crate) security_profile: Value,
    #[serde(default)]
    hardware_profile: HardwareProfile,
    #[serde(default)]
    network_profile: NetworkProfile,
    #[serde(default)]
    storage_profile: StorageProfile,
    pub(crate) instance_view: Option<InstanceView>,
}

impl VirtualMachine {
    pub(crate) fn disks(&self) -> impl Iterator<Item = MachineDisk> {
        iter::once(&self.storage_profile.os_disk).chain(&self.storage_profile.data_disks).map(|disk| {
            let is_ephemeral = disk.diff_disk_settings.is_some();
            MachineDisk {
                id: disk.managed_disk.as_ref().filter(|_| !is_ephemeral).and_then(|managed| managed.id.clone()),
                interface: disk.lun.map(|lun| lun.to_string()),
                retention: DiskRetention::deleted(is_ephemeral || disk.delete_option == Some(DeleteOption::Delete)),
                boot: disk.lun.is_none(),
            }
        })
    }

    fn cards(&self) -> impl Iterator<Item = (&str, Option<&InterfaceSettings>)> {
        self.network_profile.network_interfaces.iter().filter_map(|card| Some((card.id.as_deref()?, card.properties.as_ref())))
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
struct HardwareProfile {
    #[serde(rename = "vmSize")]
    size: Option<String>,
    #[serde(rename = "vmSizeProperties", default)]
    details: Value,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct StorageProfile {
    os_disk: AttachedDisk,
    #[serde(default)]
    data_disks: Vec<AttachedDisk>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AttachedDisk {
    lun: Option<u32>,
    managed_disk: Option<Reference>,
    delete_option: Option<DeleteOption>,
    diff_disk_settings: Option<Value>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InstanceView {
    pub hyper_v_generation: Option<String>,
    #[serde(default)]
    statuses: Vec<InstanceStatus>,
    vm_agent: Option<Agent>,
    maintenance_redeploy_status: Option<Maintenance>,
}

impl InstanceView {
    pub(crate) fn has(&self, code: &str) -> bool { self.statuses.iter().any(|status| status.code == code) }

    fn power(&self) -> &str {
        let reported = self.statuses.iter().find_map(|status| status.code.strip_prefix("PowerState/")).unwrap_or_default();
        if self.has("HibernationState/Hibernated") { "hibernated" } else { reported }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct InstanceStatus {
    code: String,
    message: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct Agent {
    #[serde(default)]
    statuses: Vec<InstanceStatus>,
}

#[derive(Debug, Clone, Deserialize)]
struct Maintenance {
    #[serde(rename = "maintenanceWindowStartTime")]
    starts: Option<Timestamp>,
    #[serde(rename = "maintenanceWindowEndTime")]
    ends: Option<Timestamp>,
    #[serde(rename = "lastOperationMessage")]
    message: Option<String>,
}

#[derive(Debug, Default)]
pub struct Shared {
    views: ResourceIndex<VirtualMachine>,
    interfaces: Interfaces,
    sizes: BTreeMap<[String; 2], Result<ResourceSku, ProviderError>>,
}

// --- [HEALTH]

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AvailabilityStatus {
    availability_state: Option<String>,
    context: Option<String>,
    summary: Option<String>,
    #[serde(rename = "occuredTime")]
    since: Option<Timestamp>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Machine {
    type Native = Resource<VirtualMachine>;
    type Related = Shared;

    const ENDPOINT: ResourceType = VIRTUAL_MACHINES;
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Writable, idempotency: Idempotency::Name };

    async fn fetch(subscription: &Subscription, id: &str) -> Result<Option<Self::Native>, ProviderError> {
        let url = queried(subscription.url(VIRTUAL_MACHINES, id)?, [("$expand", "instanceView")]);
        Ok(subscription.client.resource(&url).await?.map(|native| Resource { id: Some(url.path().to_owned()), ..native }))
    }

    async fn related(subscription: &Subscription, natives: &[Self::Native]) -> Result<Shared, ProviderError> {
        let machines = natives.iter().filter_map(|native| Some((native.location.as_ref(), native.properties.as_ref()?))).collect::<Vec<_>>();
        let cards = machines.iter().flat_map(|(_, machine)| machine.cards()).map(|(id, _)| id.to_owned()).collect();
        let sizes = machines.iter().filter_map(|(location, machine)| Some([location.cloned()?, machine.hardware_profile.size.clone()?]));
        let views = async {
            let url = queried(subscription.resource_url(["providers", VIRTUAL_MACHINES.namespace, VIRTUAL_MACHINES.name], VIRTUAL_MACHINES.version)?, [("statusOnly", "true")]);
            subscription.client.rows::<Resource<VirtualMachine>>(url).try_collect().await
        };
        let views = OptionFuture::from(machines.iter().any(|(_, machine)| machine.instance_view.is_none()).then_some(views));
        let sizes = machine_types(PROVIDER, sizes, async |[location, size]: [String; 2]| sku(subscription, &location, &size).await.map(Some));
        let (views, interfaces, sizes) = join3(views, Interfaces::read(subscription, cards), sizes).await;
        Ok(Shared { views: views.transpose()?.unwrap_or_default(), interfaces: interfaces?, sizes })
    }

    fn observe(_: &Subscription, native: Self::Native, shared: &Shared) -> Result<Observation<Self>, ProviderError> {
        let (native, machine) = native.into_parts()?;
        let view = machine.instance_view.as_ref().or_else(|| shared.views.properties(native.id.as_deref()?)?.instance_view.as_ref());
        let state = view.map_or("", InstanceView::power);
        let provisioned = native.condition();
        let power = match (&provisioned, state) {
            (Condition::Leaving, _) => PowerState::Deleting,
            (_, "creating" | "starting") => PowerState::Starting,
            (_, "running") => PowerState::Running,
            (_, "stopping" | "deallocating") => PowerState::Stopping,
            (_, "stopped") => PowerState::ShutDown,
            (_, "deallocated") => PowerState::Stopped,
            (_, "hibernated") => PowerState::Suspended,
            _ => PowerState::Unknown,
        };
        let mut reasons = view.into_iter().flat_map(|view| &view.statuses).filter(|status| status.code.starts_with("ProvisioningState/failed")).filter_map(|status| status.message.as_ref());
        let condition = match provisioned {
            Condition::Ready => power.into(),
            Condition::Failed(ended) => Condition::Failed(reasons.find(|reason| !reason.is_empty()).cloned().unwrap_or(ended)),
            Condition::Pending | Condition::Leaving => provisioned,
        };
        let disks = machine.disks().collect();
        let interfaces = machine.cards().map(|(id, settings)| NetworkInterface { id: id.to_owned(), primary: settings.is_some_and(|settings| settings.primary == Some(true)) }).collect::<Vec<_>>();
        let (public, private) = shared.interfaces.addresses(&interfaces)?;
        let is_ephemeral = machine.storage_profile.os_disk.diff_disk_settings.is_some();
        let HardwareProfile { size, details } = machine.hardware_profile;
        let size = size.ok_or_else(|| native.incomplete())?;
        let sold = shared.sizes.get(&[native.location.clone().unwrap_or_default(), size.clone()]).map(Result::as_ref);
        let hardware = sold.map_or_default(|sold| sold.map_or_else(Hardware::unknown, ResourceSku::hardware));
        let vcpus = details.get("vCPUsAvailable").and_then(|count| u32::try_from(count.as_u64()?).ok()).filter(|&count| count > 0).or(hardware.vcpus);
        let local = match sold.and_then(Result::ok).map(|sku| (sku.nvme_disks(), sku.temporary_disk())) {
            Some((Some(0), Some(1..))) => LocalStorage::Temporary,
            Some((Some(0), Some(0) | None)) => LocalStorage::None,
            Some((Some(1..) | None, _)) | None => LocalStorage::Data,
        };
        let lifecycle = if is_ephemeral { Lifecycle::Ephemeral } else { Lifecycle::Persistent { local } };
        let observed = Self { state: state.to_owned(), power, lifecycle, size: Some(size), hardware: Hardware { vcpus, ..hardware }, disks, interfaces, public, private, .. };
        let label = native.tag("Name").filter(|name| !name.is_empty()).map(str::to_owned);
        let observation = native.observe(machine.vm_id, observed)?;
        Ok(Observation { name: label.or(observation.name), condition, ..observation })
    }

    fn check(_: &Subscription, request: &Request<'_>) -> Result<(), ProviderError> {
        network(request, Owner::NOBODY)?;
        (!request.boot.kind.is_some_and(DiskKind::has_rates))
            .ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("Azure creates a boot disk without IOPS or throughput of its own. Leave both out")))?;
        request.size.name(PROVIDER).map(drop)
    }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let (launch, network) = (request.launch::<Launch>(PROVIDER)?, network(&request, owner)?);
        let image = match &launch.image {
            Image::Id(id) => match id.split('/').nth(1).unwrap_or_default().to_ascii_lowercase().as_str() {
                "communitygalleries" => json!({ "communityGalleryImageId": id }),
                "sharedgalleries" => json!({ "sharedGalleryImageId": id }),
                _ => json!({ "id": id }),
            },
            Image::Marketplace { publisher, offer, sku, version } => json!({ "publisher": publisher, "offer": offer, "sku": sku, "version": version }),
        };
        let security = launch.security.map(|security| match security {
            Security::Standard => json!({ "securityType": "Standard" }),
            Security::TrustedLaunch { secure_boot } => json!({ "securityType": "TrustedLaunch", "uefiSettings": { "secureBootEnabled": secure_boot, "vTpmEnabled": true } }),
        });
        let joined = launch.network_interface.as_deref().zip(request.network).map(|(id, attachment)| check_interface(subscription, id, attachment));
        let (joined, source) = join(OptionFuture::from(joined), launch.image.boot(subscription)).await;
        joined.transpose()?;
        let body = json!({
            "tags": { (Owner::KEY): owner, "Name": request.name },
            "zones": subscription.zones(),
            "plan": source?.plan,
            "properties": {
                "hardwareProfile": { "vmSize": request.size.name(PROVIDER)? },
                "networkProfile": network,
                "securityProfile": security,
                "storageProfile": {
                    "imageReference": image,
                    "osDisk": {
                        "name": Owner::name("boot", owner),
                        "createOption": "FromImage",
                        "deleteOption": "Detach",
                        "diskSizeGB": request.boot.bytes.map(|bytes| PROVIDER.gibibytes::<u32>(bytes)).transpose()?,
                        "managedDisk": request.boot.kind.map(|kind| json!({ "storageAccountType": kind.name })),
                    }
                },
                "osProfile": {
                    "computerName": Owner::name("vm", owner),
                    "adminUsername": request.user,
                    "customData": request.ssh_port_script().map(|script| base64::encode(format!("#!/bin/sh\n{script}\n"))),
                    "linuxConfiguration": {
                        "disablePasswordAuthentication": true,
                        "ssh": { "publicKeys": [{ "path": format!("/home/{}/.ssh/authorized_keys", request.user), "keyData": request.public_key }] }
                    }
                }
            }
        });
        subscription.put::<Self>(&request, owner, body).await
    }

    async fn mark(subscription: &Subscription, machine: &Observation<Self>, owner: Uuid) -> Result<Operation, ProviderError> {
        let (disks, interfaces) = join(disks::owned(subscription, machine), Interfaces::of(subscription, machine)).await;
        let (disks, interfaces) = (disks?, interfaces?);
        let connected = machine.observed.interfaces.iter().flat_map(|interface| interfaces.marked(&interface.id));
        let own = connected.filter(|(.., mark)| machine.owner.as_ref() == Some(mark)).map(|(kind, id, _)| (kind, id));
        let parts = disks.iter().map(|disk| (DISKS, disk.identity.id.as_str())).chain(own).chain([(VIRTUAL_MACHINES, machine.identity.id.as_str())]);
        let mark = json!({ (Owner::KEY): owner });
        Mutations::new().then_each(parts.map(|(kind, id)| subscription.merge_tags(kind, id, &mark, owner))).await
    }

    async fn apply(subscription: &Subscription, machine: &Observation<Self>, change: &Change<'_>, request: Uuid) -> Result<Operation, ProviderError> {
        let id = &machine.identity.id;
        match change {
            Change::Power(power) => {
                let (step, query): (_, &[_]) = match (power, machine.observed.power) {
                    (Power::On, _) => ("start", &[]),
                    (Power::Off, PowerState::ShutDown | PowerState::Suspended) => ("deallocate", &[]),
                    (Power::Off, _) => ("powerOff", &[]),
                    (Power::Cut, _) => ("deallocate", &[("forceDeallocate", "true")]),
                };
                let sent = subscription.act::<Self>(id, step, query, request, None).await;
                sent.map_err(|error| match (power, error.status()) {
                    (Power::Cut, Some(StatusCode::CONFLICT)) => PROVIDER.refuse(id, Refusal::State("Azure cuts no machine while another operation runs on it")),
                    _ => error,
                })
            }
            Change::Resize(size) => subscription.patch(machine, request, json!({ "properties": { "hardwareProfile": { "vmSize": size.name(PROVIDER)? } } })).await,
            Change::Retain(disposition) => {
                let (current, exclusive) = join(with_disks(subscription, machine), disks::check_exclusive(subscription, machine, Some(*disposition))).await;
                exclusive?;
                let StorageProfile { os_disk, data_disks, rest } = current?.storage_profile;
                let retained =
                    |disk: AttachedDisk, retention| AttachedDisk { delete_option: Some(if retention == DiskRetention::Delete { DeleteOption::Delete } else { DeleteOption::Detach }), ..disk };
                let data_disks = data_disks.into_iter().map(|disk| retained(disk, disposition.data)).collect();
                let storage = StorageProfile { os_disk: retained(os_disk, disposition.boot), data_disks, rest };
                subscription.patch(machine, request, json!({ "properties": { "storageProfile": storage } })).await
            }
        }
    }

    async fn check_removal(subscription: &Subscription, machine: &Observation<Self>) -> Result<(), ProviderError> {
        let (exclusive, interfaces, current) = join3(disks::check_exclusive(subscription, machine, None), Interfaces::of(subscription, machine), with_disks(subscription, machine)).await;
        exclusive?;
        let (interfaces, current) = (interfaces?, current?);
        let deleted = current.cards().filter(|(_, settings)| settings.is_some_and(|settings| settings.delete_option == Some(DeleteOption::Delete)));
        let foreign = deleted.flat_map(|(card, _)| interfaces.marked(card)).find(|(.., mark)| machine.owner.as_ref() != Some(mark));
        foreign.map_or(Ok(()), |(_, id, _)| Err(PROVIDER.refuse(id, Refusal::Foreign)))
    }
}

async fn with_disks(subscription: &Subscription, machine: &Observation<Machine>) -> Result<VirtualMachine, ProviderError> {
    let (_, live) = Machine::current(subscription, machine).await?.into_parts()?;
    live.disks().eq(machine.observed.disks.iter().cloned()).ok_or_else(|| PROVIDER.refuse(&machine.identity.id, Refusal::State("the machine's disks changed")))?;
    Ok(live)
}

fn queried<'text>(mut url: Url, query: impl IntoIterator<Item = (&'text str, &'text str)>) -> Url {
    url.query_pairs_mut().extend_pairs(query);
    url
}

// --- [ACCOUNTS]

#[async_trait]
impl Compute for Subscription {
    fn suppliers(&self) -> Suppliers<'_> { Suppliers { disks: Some(self), snapshots: Some(self), images: Some(self), addresses: Some(self) } }

    async fn health(&self, machine: &Observation<Machine>) -> Result<Report, ProviderError> {
        let url = self.below(VIRTUAL_MACHINES, &machine.identity.id, &["providers", "Microsoft.ResourceHealth", "availabilityStatuses", "current"], "2026-07-01")?;
        let (current, availability) = join(Machine::current(self, machine), self.client.find::<Resource<AvailabilityStatus>>(&url)).await;
        let (_, VirtualMachine { instance_view, .. }) = current?.into_parts()?;
        let InstanceView { vm_agent, maintenance_redeploy_status, .. } = instance_view.ok_or_else(|| ProviderError::incomplete(PROVIDER, &machine.identity.id))?;
        let AvailabilityStatus { availability_state: state, context, summary, since } = availability?.and_then(|resource| resource.properties).unwrap_or_default();
        let impaired = || Health::Impaired { since, reason: summary.clone() };
        let (host, crash) = match (state.as_deref(), context.as_deref()) {
            (None, _) => (Health::Unreported, None),
            (Some("Available" | "Degraded"), _) => (Health::Healthy, None),
            (Some("Unavailable"), Some("Platform Initiated")) => (impaired(), None),
            (Some("Unavailable"), Some("VM Initiated")) => (Health::Undetermined, Some(impaired())),
            (Some(_), _) => (Health::Undetermined, None),
        };
        let agent = vm_agent.map(|agent| agent.statuses.iter().any(|status| status.code == "ProvisioningState/succeeded"));
        let guest = crash.unwrap_or_else(|| agent.map_or(Health::Unreported, |has_started| if has_started { Health::Healthy } else { Health::Undetermined }));
        let planned = maintenance_redeploy_status.filter(|maintenance| maintenance.starts.is_some());
        let planned = planned.map(|Maintenance { starts, ends, message }| Event { kind: EventKind::Reboot, description: message, starts, ends, .. });
        let degraded = (state.as_deref() == Some("Degraded")).then(|| Event { kind: EventKind::Degradation, description: summary.clone(), starts: since, .. });
        Ok(Report { host, guest, events: Some(planned.into_iter().chain(degraded).collect()), .. })
    }
}
