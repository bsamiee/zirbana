use core::{iter, net::IpAddr};
use std::collections::BTreeMap;

use async_trait::async_trait;
use azure_core::http::{Method, Url};
use azure_core::{base64, http::poller::PollerStatus};
use futures::future::{OptionFuture, join, join_all, join3};
use futures::{StreamExt, TryStreamExt, stream, stream::BoxStream};
use itertools::Itertools;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::azure::{
    COMPUTE_API, DeleteOption, InterfaceAddress, InterfaceSettings, NETWORK_INTERFACES, NetworkInterface, NetworkProfile, PUBLIC_ADDRESSES, Reference, Resource, ResourceId, ResourceType,
    Subscription, VIRTUAL_MACHINES,
};
use zirbana_accounts::{Kind, Lookup, Natives, Observation, Operation, Owner, Provider, ProviderError, Refusal, Scope, Submission, is_same};

use super::{Change, DiskRetention, Machine, MachineDisk, NetworkAttachment, Power, PowerState, Removal, Request};
use crate::addresses::azure::PublicIp;
use crate::disks::{Disk, DiskKind, check_exclusive, owned_disks};
use crate::hardware::Hardware;
use crate::offers::azure::{ResourceSku, location_name, sku};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const PROVIDER: Provider = Provider::Azure;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub image: Image,
    pub network_interface: Option<String>,
    pub private: bool,
    pub security: Option<Security> = None,
    pub user: String,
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
    async fn plan(&self, subscription: &Subscription) -> Result<Option<Value>, ProviderError> {
        let client = &subscription.client;
        let source = match self {
            Self::Id(id) => {
                let definition = ResourceId::parse(id).and_then(|version| version.parent("images", "versions")).unwrap_or(id);
                match ResourceId::parse(definition).and_then(|image| image.parent("galleries", "images")?.split('/').nth(2)) {
                    Some(holder) => {
                        let held = Subscription { id: holder.to_owned(), ..subscription.clone() };
                        client.find::<Resource<ImageSource>>(&held.url(ResourceType { name: "galleries/images", version: "2025-12-03", ..VIRTUAL_MACHINES }, definition)?).await?
                    }
                    None => None,
                }
            }
            Self::Marketplace { publisher, offer, sku, .. } => {
                let region = location_name(subscription.region()?);
                let path: [&str; _] = ["providers", VIRTUAL_MACHINES.namespace, "locations", &region, "publishers", publisher, "artifacttypes", "vmimage", "offers", offer, "skus", sku, "versions"];
                let newest = queried(subscription.resource_url(path, COMPUTE_API)?, [("$expand", "properties"), ("$top", "1"), ("$orderby", "name desc")]);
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
pub(crate) struct VirtualMachine {
    vm_id: Option<String>,
    #[serde(default)]
    pub(crate) security_profile: Value,
    #[serde(default)]
    hardware_profile: HardwareProfile,
    #[serde(default)]
    network_profile: NetworkProfile,
    storage_profile: StorageProfile,
    pub(crate) instance_view: Option<InstanceView>,
    addresses: Option<(Vec<IpAddr>, Vec<IpAddr>)>,
}

impl VirtualMachine {
    pub(crate) fn disks(&self) -> impl Iterator<Item = MachineDisk> {
        iter::once(&self.storage_profile.os_disk).chain(&self.storage_profile.data_disks).map(|disk| {
            let is_ephemeral = disk.diff_disk_settings.is_some();
            MachineDisk {
                id: disk.managed_disk.as_ref().filter(|_| !is_ephemeral).and_then(|managed| managed.id.clone()),
                interface: disk.lun.map(|lun| lun.to_string()),
                retention: if is_ephemeral || disk.delete_option == Some(DeleteOption::Delete) { DiskRetention::Delete } else { DiskRetention::Retain },
                boot: disk.lun.is_none(),
            }
        })
    }

    fn interfaces(&self) -> Vec<super::NetworkInterface> {
        let is_primary = |held: &Resource<InterfaceSettings>| held.properties.as_ref().is_some_and(|settings| settings.primary == Some(true));
        self.network_profile.network_interfaces.iter().filter_map(|held| Some(super::NetworkInterface { id: held.id.clone()?, primary: is_primary(held) })).collect()
    }
}

#[derive(Default, Deserialize)]
struct HardwareProfile {
    #[serde(rename = "vmSize")]
    size: Option<String>,
    #[serde(rename = "vmSizeProperties", default)]
    details: Value,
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

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AttachedDisk {
    lun: Option<u32>,
    managed_disk: Option<Reference>,
    delete_option: Option<DeleteOption>,
    diff_disk_settings: Option<Value>,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InstanceView {
    pub hyper_v_generation: Option<String>,
    #[serde(default)]
    statuses: Vec<InstanceStatus>,
}

impl InstanceView {
    pub(crate) fn has(&self, code: &str) -> bool { self.statuses.iter().any(|status| status.code == code) }

    fn power(&self) -> &str {
        let reported = self.statuses.iter().find_map(|status| status.code.strip_prefix("PowerState/")).unwrap_or_default();
        if self.has("HibernationState/Hibernated") { "hibernated" } else { reported }
    }
}

#[derive(Deserialize)]
struct InstanceStatus {
    code: String,
    message: Option<String>,
}

struct MarkedNetworkResource {
    card: String,
    kind: ResourceType,
    id: String,
    mark: Owner,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Subscription> for Machine {
    type Native = Resource<Value>;

    const ENDPOINT: ResourceType = VIRTUAL_MACHINES;

    fn rows<'scope>(subscription: &'scope Subscription, lookup: Option<Lookup<'_>>) -> BoxStream<'scope, Result<Resource<Value>, ProviderError>> {
        let parts = async move {
            let views = read_resources::<Value>(subscription, VIRTUAL_MACHINES, None, Some(("statusOnly", "true")));
            let interfaces = read_resources::<NetworkInterface>(subscription, NETWORK_INTERFACES, None, None);
            let (views, cards, public) = join3(views, interfaces, read_resources::<Value>(subscription, PUBLIC_ADDRESSES, None, None)).await;
            Ok::<_, ProviderError>((views?, cards?, public?))
        };
        enrich_listing(
            subscription.rows(VIRTUAL_MACHINES, lookup),
            |_| true,
            parts,
            |native, (views, cards, public)| {
                let view = native.id.as_ref().and_then(|id| views.get(&id.to_ascii_lowercase())?.properties.as_ref()?.get("instanceView"));
                Ok(json!({ "instanceView": view, "addresses": addresses(&native.decode::<VirtualMachine>()?.interfaces(), cards, public)? }))
            },
        )
    }

    async fn fetch(subscription: &Subscription, id: &str) -> Result<Option<Resource<Value>>, ProviderError> {
        let url = queried(subscription.url(VIRTUAL_MACHINES, id)?, [("$expand", "instanceView")]);
        Ok(subscription.client.resource(&url).await?.map(|found| Resource { id: Some(url.path().to_owned()), ..found }))
    }

    async fn observe(subscription: &Subscription, native: Resource<Value>) -> Result<Observation<Self>, ProviderError> {
        let machine = native.decode::<VirtualMachine>()?;
        let (disks, interfaces) = (machine.disks().collect(), machine.interfaces());
        let removal = if machine.storage_profile.os_disk.diff_disk_settings.is_some() { Removal::Running } else { Removal::Stopped };
        let VirtualMachine { vm_id, hardware_profile, instance_view, addresses: listed, .. } = machine;
        let (size, view) = (hardware_profile.size.ok_or_else(|| native.incomplete())?, instance_view.unwrap_or_default());
        let reached = async {
            match listed {
                Some(listed) => Ok(listed),
                None => addresses(&interfaces, &read_network_interfaces(subscription, interfaces.iter().map(|held| held.id.as_str()).collect()).await?, &BTreeMap::new()),
            }
        };
        let (reached, sku) = join(reached, sku(subscription, native.location.as_deref().unwrap_or_default(), &size)).await;
        let (public, private) = reached?;
        let power = match (native.provisioning(), view.power()) {
            (Some(PollerStatus::UnknownValue(step)), _) if step.eq_ignore_ascii_case("deleting") => PowerState::Deleting,
            (_, "creating" | "starting") => PowerState::Starting,
            (_, "running") => PowerState::Running,
            (_, "stopping" | "deallocating") => PowerState::Stopping,
            (_, "stopped") => PowerState::Halted,
            (_, "deallocated") => PowerState::Stopped,
            (_, "hibernated") => PowerState::Suspended,
            _ => PowerState::Unknown,
        };
        let hardware = sku.as_ref().map_or_else(Hardware::unknown, ResourceSku::hardware);
        let vcpus = hardware_profile.details.get("vCPUsAvailable").and_then(|count| u32::try_from(count.as_u64()?).ok()).filter(|&count| count > 0).or(hardware.vcpus);
        let label = native.tag("Name").filter(|name| !name.is_empty()).map(str::to_owned);
        let ephemeral_data = removal == Removal::Running || !matches!(sku.as_ref().ok().and_then(ResourceSku::storage), Some(crate::offers::Storage::Local(0)));
        let observed = Self { state: view.power().to_owned(), power, size, hardware: Hardware { vcpus, ..hardware }, disks, ephemeral_data, interfaces, public, private, removal };
        let found = native.observe(vm_id, observed)?;
        let mut reasons = view.statuses.into_iter().filter(|status| status.code.starts_with("ProvisioningState/failed")).filter_map(|status| status.message);
        let failure = found.failure.map(|ended| reasons.find(|reason| !reason.is_empty()).unwrap_or(ended));
        Ok(Observation { name: label.or(found.name), ready: found.ready && power.is_settled(), failure, ..found })
    }

    async fn create(subscription: &Subscription, request: Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let launch = request.launch::<Launch>(PROVIDER)?;
        (!request.boot.kind.is_some_and(DiskKind::has_rates))
            .ok_or_else(|| PROVIDER.refuse(request.name, Refusal::Unsupported("Azure creates a boot disk without IOPS or throughput of its own. Leave both out")))?;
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
        let (network, plan) = join(network(subscription, launch, &request, owner), launch.image.plan(subscription)).await;
        let body = json!({
            "tags": { (Owner::KEY): owner, "Name": request.name },
            "zones": subscription.zones(),
            "plan": plan?,
            "properties": {
                "hardwareProfile": { "vmSize": request.size.name(PROVIDER)? },
                "networkProfile": network?,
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
                    "adminUsername": launch.user,
                    "customData": request.ssh_port_script().map(|script| base64::encode(format!("#!/bin/sh\n{script}\n"))),
                    "linuxConfiguration": {
                        "disablePasswordAuthentication": true,
                        "ssh": { "publicKeys": [{ "path": format!("/home/{}/.ssh/authorized_keys", launch.user), "keyData": request.public_key }] }
                    }
                }
            }
        });
        subscription.put::<Self>(&request, owner, body).await
    }

    async fn mark(subscription: &Subscription, found: &Observation<Self>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (disks, connected) = join(owned_disks(subscription, found), marked_network_resources(subscription, found)).await;
        let connected = connected?.into_iter().filter(|part| found.owner.as_ref() == Some(&part.mark)).map(|part| (part.kind, part.id));
        let parts = disks?.into_iter().map(|disk| (<Disk as Kind<Subscription>>::ENDPOINT, disk.identity.id)).chain(connected);
        for (place, (kind, id)) in parts.chain([(<Self as Kind<Subscription>>::ENDPOINT, found.identity.id.clone())]).enumerate() {
            let marked = subscription.client.tag(&subscription.url(kind, &id)?, "Merge", &json!({ (Owner::KEY): owner }), owner).await;
            marked.map_err(|error| if place == 0 { error } else { error.unconfirmed() })?;
        }
        Ok(None)
    }

    async fn apply(subscription: &Subscription, found: &Observation<Self>, change: &Change<'_>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = &found.identity.id;
        match change {
            Change::Power(power) => {
                let is_possible = *power == Power::On || found.observed.removal == Removal::Stopped;
                is_possible.ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("Azure stops no machine with an ephemeral boot disk")))?;
                let (step, is_cut) = match (power, found.observed.power) {
                    (Power::On, _) => ("start", false),
                    (_, PowerState::Halted | PowerState::Suspended) => ("deallocate", false),
                    (stop, _) => ("powerOff", *stop == Power::Cut),
                };
                match command(subscription, id, step, is_cut.then_some(("skipShutdown", "true")), request, None).await {
                    Err(error) if is_cut && error.status() == Some(StatusCode::CONFLICT) =>
                        Err(PROVIDER.refuse(id, Refusal::Unsupported("Azure cuts no machine while another operation runs on it. Wait for that one to end"))),
                    sent => sent,
                }
            }
            Change::Resize(size) => subscription.patch(found, request, json!({ "properties": { "hardwareProfile": { "vmSize": size.name(PROVIDER)? } } })).await,
            Change::Retain(disposition) => {
                let (machine, exclusive) = join(with_disks(subscription, found), check_exclusive(subscription, found, Some(*disposition))).await;
                exclusive?;
                let mut storage = machine?.storage_profile;
                let kept = |retention| Some(if retention == DiskRetention::Delete { DeleteOption::Delete } else { DeleteOption::Detach });
                storage.os_disk.delete_option = kept(disposition.boot);
                storage.data_disks.iter_mut().for_each(|disk| disk.delete_option = kept(disposition.data));
                subscription.patch(found, request, json!({ "properties": { "storageProfile": storage } })).await
            }
        }
    }

    async fn check_removal(subscription: &Subscription, found: &Observation<Self>) -> Result<(), ProviderError> {
        let machine = with_disks(subscription, found);
        let (exclusive, connected, machine) = join3(check_exclusive(subscription, found, None), marked_network_resources(subscription, found), machine).await;
        let connected = exclusive.and(connected)?;
        let NetworkProfile { network_interfaces } = machine?.network_profile;
        let is_deleted = |held: &Resource<InterfaceSettings>| held.properties.as_ref().is_some_and(|settings| settings.delete_option == Some(DeleteOption::Delete));
        let deleted = network_interfaces.iter().filter(|held| is_deleted(held)).filter_map(|held| held.id.as_deref()).collect::<Vec<_>>();
        let lost = connected.into_iter().find(|part| found.owner.as_ref() != Some(&part.mark) && deleted.iter().any(|id| is_same(PROVIDER, id, &part.card)));
        lost.map_or(Ok(()), |part| Err(PROVIDER.refuse(part.id, Refusal::Foreign)))
    }
}

// --- [REQUESTS]

async fn with_disks(subscription: &Subscription, machine: &Observation<Machine>) -> Result<VirtualMachine, ProviderError> {
    let live = current(subscription, machine).await?;
    live.disks().eq(machine.observed.disks.iter().cloned()).ok_or_else(|| PROVIDER.refuse(&machine.identity.id, Refusal::State("the machine's disks changed")))?;
    Ok(live)
}

pub(crate) async fn current(subscription: &Subscription, machine: &Observation<Machine>) -> Result<VirtualMachine, ProviderError> {
    let id = &machine.identity.id;
    let native = <Machine as Kind<Subscription>>::fetch(subscription, id).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
    let live = native.decode::<VirtualMachine>()?;
    live.vm_id.as_deref().is_some_and(|held| is_same(PROVIDER, held, &machine.identity.immutable)).ok_or_else(|| PROVIDER.refuse(id, Refusal::Replaced))?;
    (native.owner().filter(|mark| !mark.is_nobody()) == machine.owner).ok_or_else(|| PROVIDER.refuse(id, Refusal::Foreign))?;
    Ok(live)
}

pub(crate) async fn command(subscription: &Subscription, machine: &str, step: &str, query: Option<(&str, &str)>, request: Uuid, body: Option<&Value>) -> Result<Option<Operation>, ProviderError> {
    let mut url = queried(subscription.url(VIRTUAL_MACHINES, machine)?, query);
    url.path_segments_mut().map_err(|()| ProviderError::incomplete(PROVIDER, machine))?.push(step);
    subscription.client.change(Method::Post, &url, None, request, body).await
}

fn queried<'text>(mut url: Url, query: impl IntoIterator<Item = (&'text str, &'text str)>) -> Url {
    url.query_pairs_mut().extend_pairs(query);
    url
}

async fn find<P: DeserializeOwned>(subscription: &Subscription, kind: ResourceType, id: &str) -> Result<P, ProviderError> {
    let found = subscription.client.find::<Resource<P>>(&subscription.url(kind, id)?).await?;
    found.and_then(|native| native.properties).ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))
}

pub(crate) async fn read_resources<P>(subscription: &Subscription, kind: ResourceType, ids: Option<Vec<&str>>, query: Option<(&str, &str)>) -> Result<BTreeMap<String, Resource<P>>, ProviderError>
where P: DeserializeOwned + Send + 'static {
    let found = match ids {
        Some(ids) => {
            let own = ids.into_iter().filter(|id| ResourceId::parse(id).is_some_and(|held| held.parent("providers", kind.name).is_some()));
            let read = join_all(own.map(async |id| subscription.client.find::<Resource<P>>(&queried(subscription.url(kind, id)?, query)).await)).await;
            read.into_iter().flatten_ok().collect::<Result<Vec<_>, _>>()?
        }
        None => subscription.client.list::<Resource<P>>(queried(subscription.resource_url(["providers", kind.namespace, kind.name], kind.version)?, query)).try_collect().await?,
    };
    Ok(found.into_iter().filter_map(|held| Some((held.id.as_deref()?.to_ascii_lowercase(), held))).collect())
}

pub(crate) fn enrich_listing<'scope, Parts: Send + 'scope>(
    found: BoxStream<'scope, Result<Resource<Value>, ProviderError>>,
    needs: fn(&Resource<Value>) -> bool,
    parts: impl Future<Output = Result<Parts, ProviderError>> + Send + 'scope,
    fields: impl Fn(&Resource<Value>, &Parts) -> Result<Value, ProviderError> + Send + 'scope,
) -> BoxStream<'scope, Result<Resource<Value>, ProviderError>> {
    let read = async move {
        let found = found.collect::<Vec<_>>().await;
        let parts = OptionFuture::from(found.iter().any(|row| row.as_ref().is_ok_and(needs)).then_some(parts)).await.transpose();
        let (parts, failure) = match parts {
            Ok(parts) => (parts, None),
            Err(error) => (None, Some(Err(error))),
        };
        let whole = move |mut native: Resource<Value>| {
            let extra = parts.as_ref().filter(|_| needs(&native)).map(|parts| fields(&native, parts)).transpose()?;
            if let (Some(Value::Object(properties)), Some(Value::Object(extra))) = (&mut native.properties, extra) {
                properties.extend(extra);
            }
            Ok(native)
        };
        stream::iter(found.into_iter().map(move |row| row.and_then(&whole)).chain(failure))
    };
    stream::once(read).flatten().boxed()
}

// --- [NETWORKS]

pub(crate) async fn read_network_interfaces(subscription: &Subscription, ids: Vec<&str>) -> Result<BTreeMap<String, Resource<NetworkInterface>>, ProviderError> {
    read_resources(subscription, NETWORK_INTERFACES, Some(ids), Some(("$expand", "ipConfigurations/publicIPAddress"))).await
}

async fn marked_network_resources(subscription: &Subscription, machine: &Observation<Machine>) -> Result<Vec<MarkedNetworkResource>, ProviderError> {
    let cards = read_network_interfaces(subscription, machine.observed.interfaces.iter().map(|held| held.id.as_str()).collect()).await?;
    let parts = cards.iter().flat_map(|(id, card)| {
        let deleted = configurations(card).filter_map(|part| PublicIp::from_configuration(part).transpose()).filter_ok(|address| address.properties.as_ref().is_some_and(PublicIp::is_deleted));
        let addresses = deleted.map(|address| address.and_then(|address| Ok((PUBLIC_ADDRESSES, address.path()?.to_owned(), address.owner()))));
        let marked = iter::once(Ok((NETWORK_INTERFACES, id.clone(), card.owner()))).chain(addresses);
        marked.filter_map_ok(|(kind, part, mark)| Some(MarkedNetworkResource { card: id.clone(), kind, id: part, mark: mark? }))
    });
    parts.collect()
}

fn configurations(card: &Resource<NetworkInterface>) -> impl Iterator<Item = &InterfaceAddress> {
    card.properties.iter().flat_map(|settings| &settings.ip_configurations).filter_map(|held| held.properties.as_ref())
}

fn addresses(
    attached: &[super::NetworkInterface],
    cards: &BTreeMap<String, Resource<NetworkInterface>>,
    listed: &BTreeMap<String, Resource<Value>>,
) -> Result<(Vec<IpAddr>, Vec<IpAddr>), ProviderError> {
    let reached = attached.iter().sorted_by_key(|held| !held.primary).filter_map(|held| cards.get(&held.id.to_ascii_lowercase()));
    let configurations = reached.flat_map(configurations).sorted_by_key(|held| held.primary != Some(true)).collect::<Vec<_>>();
    let assigned = configurations.iter().filter_map(|held| {
        let listed = held.public_ip_address.as_ref().and_then(|address| listed.get(&address.id.as_ref()?.to_ascii_lowercase()));
        listed.map_or_else(|| PublicIp::from_configuration(held), |found| PROVIDER.decode(json!(found)).map(Some)).transpose()
    });
    let assigned = assigned.filter_map_ok(|address| address.properties?.ip_address).collect::<Result<_, _>>()?;
    let private = configurations.iter().filter_map(|held| held.private_ip_address.as_deref()).filter(|address| !address.contains('/')).unique().map(str::parse::<IpAddr>);
    Ok((assigned, private.collect::<Result<_, _>>().map_err(ProviderError::sdk(PROVIDER, "read an assigned IP address"))?))
}

async fn network(subscription: &Subscription, launch: &Launch, request: &Request<'_>, owner: Uuid) -> Result<Value, ProviderError> {
    match (&launch.network_interface, request.network) {
        (Some(id), wanted) => {
            OptionFuture::from(wanted.map(|wanted| check_interface(subscription, id, wanted))).await.transpose()?;
            Ok(json!({ "networkInterfaces": [{ "id": id, "properties": { "primary": true, "deleteOption": "Detach" } }] }))
        }
        (None, Some(wanted)) => {
            let tags = json!({ (Owner::KEY): owner });
            let address = json!({
                "name": Owner::name("address", owner),
                "tags": tags,
                "sku": { "name": "Standard", "tier": "Regional" },
                "properties": { "deleteOption": "Delete", "publicIPAllocationMethod": "Static" }
            });
            let settings = json!({
                "primary": true,
                "deleteOption": "Delete",
                "enableIPForwarding": wanted.ip_forwarding,
                "ipConfigurations": [{
                    "name": "primary",
                    "properties": { "primary": true, "subnet": { "id": wanted.subnet }, "publicIPAddressConfiguration": (!launch.private).then_some(address) }
                }]
            });
            Ok(json!({ "networkApiVersion": "2022-11-01", "networkInterfaceConfigurations": [{ "name": Owner::name("interface", owner), "tags": tags, "properties": settings }] }))
        }
        (None, None) => Err(PROVIDER.refuse(request.name, "a virtual machine needs a network, or the ID of a network interface")),
    }
}

async fn check_interface(subscription: &Subscription, id: &str, wanted: &NetworkAttachment) -> Result<(), ProviderError> {
    let held = find::<NetworkInterface>(subscription, NETWORK_INTERFACES, id).await?;
    let is_joined = held.ip_configurations.iter().filter_map(|part| part.properties.as_ref()?.subnet.as_ref()?.id.as_deref()).any(|subnet| is_same(PROVIDER, subnet, &wanted.subnet));
    let is_usable = is_joined && (!wanted.ip_forwarding || held.enable_ip_forwarding == Some(true));
    is_usable.ok_or_else(|| PROVIDER.refuse(id, "the network interface is in another subnet, or forwards no traffic"))
}
