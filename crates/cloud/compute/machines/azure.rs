use core::iter;
use core::net::IpAddr;
use std::collections::HashMap;

use async_trait::async_trait;
use azure_core::http::poller::PollerStatus;
use azure_core::http::{Method, Url};
use futures::future::{join, join_all};
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{COMPUTE_API, NETWORK_API, Reference, Resource, ResourceId, ResourceType, Subscription, identified_url, resource_url};
use zirbana_accounts::{Kind, Location, Lookup, Natives, Observation, Operation, Owner, Provider, ProviderError, Refusal, Scope, Submission, is_same};

use super::{Change, DiskDisposition, DiskRetention, Machine, MachineDisk, NetworkAttachment, Power, PowerState, Request};
use crate::disks::check_exclusive;
use crate::hardware::Hardware;
use crate::offers::azure::{ResourceSku, location_name, sku};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Azure;

const VIRTUAL_MACHINES: ResourceType = ResourceType { namespace: "Microsoft.Compute", name: "virtualMachines", version: COMPUTE_API };
pub(crate) const NETWORK_INTERFACES: ResourceType = ResourceType { namespace: "Microsoft.Network", name: "networkInterfaces", version: NETWORK_API };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub image: Image,
    pub network_interface: Option<String>,
    pub private: bool,
    pub user: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Image {
    Id(String),
    Marketplace { publisher: String, offer: String, sku: String, version: String },
}

impl Image {
    fn reference(&self) -> Value {
        match self {
            Self::Id(id) => {
                let field = match id.split('/').nth(1).unwrap_or_default().to_ascii_lowercase().as_str() {
                    "communitygalleries" => "communityGalleryImageId",
                    "sharedgalleries" => "sharedGalleryImageId",
                    _ => "id",
                };
                json!({ (field): id })
            }
            Self::Marketplace { publisher, offer, sku, version } => json!({ "publisher": publisher, "offer": offer, "sku": sku, "version": version }),
        }
    }

    async fn plan(&self, subscription: &Subscription) -> Result<Option<Value>, ProviderError> {
        let client = &subscription.client;
        let source = match self {
            Self::Id(id) => {
                let definition = ResourceId::parse(id).and_then(|version| version.parent("images", "versions")).unwrap_or(id);
                match ResourceId::parse(definition).and_then(|image| image.parent("galleries", "images")?.split('/').nth(2)) {
                    Some(holder) => client.find::<Resource<ImageSource>>(&identified_url(holder, definition, VIRTUAL_MACHINES.namespace, "galleries/images", "2025-12-03")?).await?,
                    None => None,
                }
            }
            Self::Marketplace { publisher, offer, sku, .. } => {
                let region = location_name(subscription.region()?);
                let path: [&str; _] = ["providers", VIRTUAL_MACHINES.namespace, "locations", &region, "publishers", publisher, "artifacttypes", "vmimage", "offers", offer, "skus", sku, "versions"];
                let newest = queried(resource_url(&subscription.id, &path, COMPUTE_API)?, &[("$expand", "properties"), ("$top", "1"), ("$orderby", "name desc")]);
                client.find::<Vec<Resource<ImageSource>>>(&newest).await?.into_iter().flatten().next()
            }
        };
        Ok(source.and_then(|source| source.properties?.plan))
    }
}

#[derive(Deserialize)]
struct ImageSource {
    #[serde(alias = "purchasePlan")]
    plan: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VirtualMachine {
    vm_id: Option<String>,
    provisioning_state: Option<PollerStatus>,
    hardware_profile: Option<HardwareProfile>,
    #[serde(default)]
    network_profile: NetworkProfile,
    storage_profile: StorageProfile,
    instance_view: Option<InstanceView>,
}

#[derive(Deserialize)]
struct HardwareProfile {
    #[serde(rename = "vmSize")]
    size: Option<String>,
    #[serde(rename = "vmSizeProperties")]
    details: Option<SizeDetails>,
}

#[derive(Deserialize)]
struct SizeDetails {
    #[serde(rename = "vCPUsAvailable")]
    vcpus_available: Option<u32>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct NetworkProfile {
    network_interfaces: Vec<Resource<InterfaceSettings>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InterfaceSettings {
    primary: Option<bool>,
    delete_option: Option<DeleteOption>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Interface {
    #[serde(rename = "enableIPForwarding")]
    forwards: Option<bool>,
    #[serde(default)]
    ip_configurations: Vec<Resource<IpConfiguration>>,
}

#[derive(Deserialize)]
struct IpConfiguration {
    primary: Option<bool>,
    subnet: Option<Reference>,
    #[serde(rename = "privateIPAddress")]
    private: Option<String>,
    #[serde(rename = "publicIPAddress")]
    public: Option<Resource<PublicAddress>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PublicAddress {
    ip_address: Option<IpAddr>,
    delete_option: Option<DeleteOption>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct StorageProfile {
    os_disk: AttachedDisk,
    #[serde(default)]
    data_disks: Vec<AttachedDisk>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

impl StorageProfile {
    fn disks(self) -> impl Iterator<Item = MachineDisk> { iter::once(self.os_disk).chain(self.data_disks).map(MachineDisk::from) }

    fn retained(self, disposition: DiskDisposition) -> Self {
        let kept = |disk: AttachedDisk, retention| AttachedDisk { delete_option: Some(if retention == DiskRetention::Delete { DeleteOption::Delete } else { DeleteOption::Detach }), ..disk };
        Self { os_disk: kept(self.os_disk, disposition.boot), data_disks: self.data_disks.into_iter().map(|disk| kept(disk, disposition.data)).collect(), rest: self.rest }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AttachedDisk {
    lun: Option<u32>,
    managed_disk: Option<Resource<Value>>,
    delete_option: Option<DeleteOption>,
    diff_disk_settings: Option<Value>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

#[derive(PartialEq, Eq, Deserialize, Serialize)]
enum DeleteOption {
    Delete,
    #[serde(other)]
    Detach,
}

impl From<AttachedDisk> for MachineDisk {
    fn from(disk: AttachedDisk) -> Self {
        let is_ephemeral = disk.diff_disk_settings.is_some();
        Self {
            id: disk.managed_disk.filter(|_| !is_ephemeral).and_then(|managed| managed.id),
            interface: disk.lun.map(|lun| lun.to_string()),
            retention: if is_ephemeral || disk.delete_option == Some(DeleteOption::Delete) { DiskRetention::Delete } else { DiskRetention::Retain },
            boot: disk.lun.is_none(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InstanceView {
    pub hyper_v_generation: Option<String>,
    #[serde(default)]
    statuses: Vec<InstanceStatus>,
}

impl InstanceView {
    pub(crate) fn is_generalized(&self) -> bool { self.codes().contains("OSState/generalized") }

    fn power(&self) -> Option<&str> { self.codes().find_map(|code| code.strip_prefix("PowerState/")) }

    fn failure(&self) -> Option<&str> {
        let failed = self.statuses.iter().filter(|status| status.code.as_deref().is_some_and(|code| code.starts_with("ProvisioningState/failed")));
        failed.filter_map(|status| status.message.as_deref()).find(|message| !message.is_empty())
    }

    fn codes(&self) -> impl Iterator<Item = &str> { self.statuses.iter().filter_map(|status| status.code.as_deref()) }
}

#[derive(Deserialize)]
struct InstanceStatus {
    code: Option<String>,
    message: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Machine {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = VIRTUAL_MACHINES;

    fn rows<'scope>(subscription: &'scope Subscription, lookup: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Resource<Value>, ProviderError>> {
        let machines = subscription.rows(VIRTUAL_MACHINES, lookup);
        let read = async move {
            let running = queried(resource_url(&subscription.id, &["providers", VIRTUAL_MACHINES.namespace, VIRTUAL_MACHINES.name], COMPUTE_API)?, &[("statusOnly", "true")]);
            let (machines, running) = join(machines.try_collect::<Vec<_>>(), subscription.client.list::<Resource<Value>>(running).try_collect::<Vec<_>>()).await;
            let running = running?.into_iter().filter_map(|held| Some((held.id?.to_ascii_lowercase(), held.properties?))).collect::<HashMap<_, _>>();
            let joined = machines?.into_iter().map(move |machine| {
                let status = machine.id.as_deref().and_then(|id| running.get(&id.to_ascii_lowercase())).cloned();
                let settings = [status, machine.properties].into_iter().flatten().filter_map(|part| if let Value::Object(fields) = part { Some(fields) } else { None });
                Ok::<_, ProviderError>(Resource { properties: Some(settings.flatten().collect()), ..machine })
            });
            Ok::<_, ProviderError>(stream::iter(joined))
        };
        stream::once(read).try_flatten().boxed()
    }

    async fn fetch(subscription: &Subscription, id: &str) -> Result<Option<Resource<Value>>, ProviderError> {
        let url = queried(subscription.url(VIRTUAL_MACHINES, id)?, &[("$expand", "instanceView")]);
        Ok(subscription.client.resource(&url).await?.map(|found| Resource { id: Some(url.path().to_owned()), ..found }))
    }

    async fn observe(subscription: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let VirtualMachine { vm_id, provisioning_state, hardware_profile, network_profile, storage_profile, instance_view: view } = native.decode()?;
        let (size, details) = hardware_profile.and_then(|profile| Some((profile.size?, profile.details))).ok_or_else(|| native.incomplete())?;
        let attached = network_profile.network_interfaces.into_iter();
        let attached = attached.filter_map(|held| Some(super::NetworkInterface { id: held.id?, primary: held.properties.is_some_and(|settings| settings.primary == Some(true)) }));
        let attached = attached.collect::<Vec<_>>();
        let (addresses, sku) = join(addresses(subscription, &attached), sku(subscription, native.location.as_deref().unwrap_or_default(), &size)).await;
        let (public, private) = addresses?;
        let state = view.as_ref().and_then(InstanceView::power).unwrap_or_default().to_owned();
        let reason = view.as_ref().and_then(InstanceView::failure).map(str::to_owned);
        let power = match (&provisioning_state, state.as_str()) {
            (Some(PollerStatus::UnknownValue(step)), _) if step.eq_ignore_ascii_case("deleting") => PowerState::Deleting,
            (_, "creating" | "starting") => PowerState::Starting,
            (_, "running") => PowerState::Running,
            (_, "stopping" | "deallocating") => PowerState::Stopping,
            (_, "stopped") => PowerState::Halted,
            (_, "deallocated") => PowerState::Stopped,
            _ => PowerState::Unknown,
        };
        let hardware = sku.as_ref().map_or_else(Hardware::unknown, ResourceSku::hardware);
        let vcpus = details.and_then(|details| details.vcpus_available).map_or(hardware.vcpus, |count| (count > 0).then_some(count));
        let label = native.tag("Name").filter(|name| !name.is_empty()).map(str::to_owned);
        let observed = Self { state, power, size, hardware: Hardware { vcpus, ..hardware }, disks: storage_profile.disks().collect(), interfaces: attached, public, private };
        let found = native.observe(vm_id, provisioning_state.as_ref(), observed)?;
        Ok(Observation { name: label.or(found.name), ready: found.ready && power.is_settled(), failure: found.failure.map(|ended| reason.unwrap_or(ended)), ..found })
    }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let launch = request.launch::<Launch>(PROVIDER)?;
        let has_rates = request.boot.kind.is_some_and(|kind| kind.iops.is_some() || kind.throughput.is_some());
        (!has_rates).ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("Azure creates a boot disk without IOPS or throughput of its own. Leave both out")))?;
        let (network, plan) = join(interfaces(subscription, launch, &request, owner), launch.image.plan(subscription)).await;
        let body = json!({
            "tags": { (Owner::KEY): owner, "Name": request.name },
            "zones": subscription.zones(),
            "plan": plan?,
            "properties": {
                "hardwareProfile": { "vmSize": request.size.name(PROVIDER)? },
                "networkProfile": network?,
                "storageProfile": {
                    "imageReference": launch.image.reference(),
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
                    "adminUsername": launch.user,
                    "linuxConfiguration": {
                        "disablePasswordAuthentication": true,
                        "ssh": { "publicKeys": [{ "path": format!("/home/{}/.ssh/authorized_keys", launch.user), "keyData": request.public_key }] }
                    }
                }
            }
        });
        subscription.put::<Self>(&Owner::name("resource", owner), owner, body).await
    }

    async fn apply(subscription: &Subscription, found: &Observation<Self>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        match change {
            Change::Power(Power::On) => command(subscription, id, "start", request, None).await,
            Change::Power(stop) => {
                let keeps_boot = found.observed.disks.iter().all(|disk| disk.id.is_some());
                keeps_boot.ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("Azure stops no machine with an ephemeral boot disk")))?;
                match (found.observed.power, *stop == Power::Cut) {
                    (PowerState::Halted, _) => command(subscription, id, "deallocate", request, None).await,
                    (_, is_cut) => {
                        let url = queried(child(subscription, id, "powerOff")?, &[("skipShutdown", is_cut.to_string().as_str())]);
                        match subscription.client.change(Method::Post, &url, None, request, None::<&Value>).await {
                            Err(error) if is_cut && error.status() == Some(StatusCode::CONFLICT) =>
                                Err(PROVIDER.refuse(id, Refusal::Unsupported("Azure cuts no machine while another operation runs on it. Wait for that one to end"))),
                            sent => sent,
                        }
                    }
                }
            }
            Change::Resize(size) => subscription.patch(found, request, json!({ "properties": { "hardwareProfile": { "vmSize": size.name(PROVIDER)? } } })).await,
            Change::Retain(disposition) => {
                let is_kept = found.observed.disks.iter().all(|disk| disk.id.is_some() || disk.retention == disposition.for_disk(disk));
                is_kept.ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("deleting it deletes its ephemeral boot disk")))?;
                let (machine, exclusive) = join(find(subscription, id), check_exclusive(subscription, found, Some(*disposition))).await;
                exclusive?;
                let storage = machine?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?.storage_profile.retained(*disposition);
                subscription.patch(found, request, json!({ "properties": { "storageProfile": storage } })).await
            }
        }
    }

    async fn check_removal(subscription: &Subscription, found: &Observation<Self>) -> Result<(), ProviderError> {
        let attached = async {
            let machine = find(subscription, &found.identity.id).await?;
            let held = machine.into_iter().flat_map(|machine| machine.network_profile.network_interfaces);
            let deleted = held.filter(|held| held.properties.as_ref().is_some_and(|settings| settings.delete_option == Some(DeleteOption::Delete))).filter_map(|held| held.id).collect::<Vec<_>>();
            let interfaces = join_all(deleted.iter().map(|id| interface(subscription, id))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
            let mut marks = interfaces.iter().flatten().flat_map(|card| {
                let addresses = card.properties.iter().flat_map(|settings| &settings.ip_configurations).filter_map(|part| part.properties.as_ref()?.public.as_ref());
                let released = addresses.filter(|address| address.properties.as_ref().is_some_and(|settings| settings.delete_option == Some(DeleteOption::Delete)));
                iter::once((&card.id, card.owner())).chain(released.map(|address| (&address.id, address.owner())))
            });
            let foreign = marks.find(|(_, mark)| mark.is_some() && *mark != found.owner);
            foreign.map_or(Ok(()), |(id, _)| Err(PROVIDER.refuse(id.as_deref().unwrap_or_default(), Refusal::Foreign)))
        };
        let (exclusive, attached) = join(check_exclusive(subscription, found, None), attached).await;
        exclusive.and(attached)
    }
}

pub(crate) async fn command(subscription: &Subscription, machine: &str, command: &str, request: Uuid, body: Option<&Value>) -> Result<Option<Operation>, ProviderError> {
    subscription.client.change(Method::Post, &child(subscription, machine, command)?, None, request, body).await
}

fn queried(mut url: Url, query: &[(&str, &str)]) -> Url {
    url.query_pairs_mut().extend_pairs(query);
    url
}

fn child(subscription: &Subscription, machine: &str, name: &str) -> Result<Url, ProviderError> {
    let mut url = subscription.url(VIRTUAL_MACHINES, machine)?;
    url.path_segments_mut().map_err(|()| ProviderError::incomplete(PROVIDER, machine))?.push(name);
    Ok(url)
}

pub(crate) async fn disks_of(subscription: &Subscription, id: &str) -> Result<Vec<MachineDisk>, ProviderError> {
    Ok(find(subscription, id).await?.into_iter().flat_map(|machine| machine.storage_profile.disks()).collect())
}

async fn find(subscription: &Subscription, id: &str) -> Result<Option<VirtualMachine>, ProviderError> {
    Ok(subscription.client.find::<Resource<VirtualMachine>>(&subscription.url(VIRTUAL_MACHINES, id)?).await?.and_then(|native| native.properties))
}

async fn addresses(subscription: &Subscription, attached: &[super::NetworkInterface]) -> Result<(Vec<IpAddr>, Vec<IpAddr>), ProviderError> {
    let interfaces = join_all(attached.iter().sorted_by_key(|held| !held.primary).map(|held| interface(subscription, &held.id))).await;
    let configurations = interfaces.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().flatten().filter_map(|held| held.properties).flat_map(|settings| settings.ip_configurations).filter_map(|held| held.properties);
    let configurations = configurations.sorted_by_key(|held| held.primary != Some(true)).collect::<Vec<_>>();
    let public = configurations.iter().filter_map(|held| held.public.as_ref()?.properties.as_ref()?.ip_address).collect();
    let private = configurations.iter().filter_map(|held| held.private.as_deref()).filter(|address| !address.contains('/')).unique().map(str::parse::<IpAddr>);
    Ok((public, private.collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "read an assigned IP address"))?))
}

async fn interface(subscription: &Subscription, id: &str) -> Result<Option<Resource<Interface>>, ProviderError> {
    subscription.client.find(&queried(subscription.url(NETWORK_INTERFACES, id)?, &[("$expand", "ipConfigurations/publicIPAddress")])).await
}

async fn interfaces(subscription: &Subscription, launch: &Launch, request: &Request<'_>, owner: Uuid) -> Result<Value, ProviderError> {
    match (&launch.network_interface, request.network) {
        (Some(id), network) => {
            check_interface(subscription, id, network).await?;
            Ok(json!({ "networkInterfaces": [{ "id": id, "properties": { "primary": true, "deleteOption": "Detach" } }] }))
        }
        (None, Some(network)) => {
            let tags = json!({ (Owner::KEY): owner });
            let public = (!launch.private).then(|| {
                json!({
                    "name": Owner::name("address", owner),
                    "tags": tags,
                    "sku": { "name": "Standard", "tier": "Regional" },
                    "properties": { "deleteOption": "Delete", "publicIPAllocationMethod": "Static" }
                })
            });
            let address = json!({ "primary": true, "subnet": { "id": network.subnet }, "publicIPAddressConfiguration": public });
            let settings = json!({
                "primary": true,
                "deleteOption": "Delete",
                "enableIPForwarding": network.ip_forwarding,
                "ipConfigurations": [{ "name": "primary", "properties": address }]
            });
            Ok(json!({ "networkApiVersion": "2022-11-01", "networkInterfaceConfigurations": [{ "name": Owner::name("interface", owner), "tags": tags, "properties": settings }] }))
        }
        (None, None) => Err(PROVIDER.refuse(request.name, "a virtual machine needs a network, or the ID of a network interface")),
    }
}

async fn check_interface(subscription: &Subscription, id: &str, network: Option<&NetworkAttachment>) -> Result<(), ProviderError> {
    let held = interface(subscription, id).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
    let joins = |settings: &Interface, wanted: &NetworkAttachment| {
        let mut subnets = settings.ip_configurations.iter().filter_map(|configured| configured.properties.as_ref()?.subnet.as_ref()?.id.as_deref());
        subnets.any(|subnet| is_same(PROVIDER, subnet, &wanted.subnet)) && (!wanted.ip_forwarding || settings.forwards == Some(true))
    };
    let is_usable = subscription.location.contains(PROVIDER, &Location { region: held.location, zone: None })
        && network.is_none_or(|network| held.properties.as_ref().is_some_and(|settings| joins(settings, network)));
    is_usable.ok_or_else(|| PROVIDER.refuse(id, "the network interface is in another region or subnet, or forwards no traffic"))
}
