use azure_core::http::headers::ETAG;
use azure_core::http::{Method, Request, Url};
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_document::machine::assets::AddressFamily;
use zirbana_document::wire::read;

use super::storage::{create, observed, owns, same_id};
use super::{AzureReceipt, receipt};
use crate::account::Provider;
use crate::azure::network::{NetworkInterface, PublicIp};
use crate::azure::{NETWORK_API, Resource, ResourceManager, Revision, arm, resource};
use crate::compute::ALLOCATION_LABEL;
use crate::compute::assets::Identity;
use crate::error::{VendorsError, sdk};

pub(in crate::compute) async fn reserve(manager: &ResourceManager, location: (&str, &str), region: &str, family: AddressFamily, attempt: Uuid) -> Result<AzureReceipt, VendorsError> {
    let url = address_url(location, attempt)?;
    let version = match family {
        AddressFamily::Ipv4 => "IPv4",
        AddressFamily::Ipv6 => "IPv6",
    };
    match recover(manager, location, attempt).await? {
        Some(current)
            if same_id(current.location.as_deref(), Some(region))
                && current.sku.as_ref().is_some_and(|sku| same_id(sku.name.as_deref(), Some("Standard")) && same_id(sku.tier.as_deref(), Some("Regional")))
                && current.properties.as_ref().is_some_and(|properties| same_id(properties.version.as_deref(), Some(version)) && same_id(properties.method.as_deref(), Some("Static"))) =>
            Ok(observed(&url)),
        Some(_) => Err(sdk(Provider::Azure, "reserve the Azure public address")(format!("{} already has a different location, address family, SKU or allocation method", url.path()))),
        None => {
            let settings = json!({
                "location": region,
                "tags": { (ALLOCATION_LABEL): attempt },
                "sku": { "name": "Standard", "tier": "Regional" },
                "properties": { "publicIPAllocationMethod": "Static", "publicIPAddressVersion": version, "deleteOption": "Detach" }
            });
            create(manager, &url, &settings, attempt).await
        }
    }
}

pub(in crate::compute) async fn recover(manager: &ResourceManager, location: (&str, &str), attempt: Uuid) -> Result<Option<Resource<PublicIp>>, VendorsError> {
    let url = address_url(location, attempt)?;
    manager
        .find(&url)
        .await?
        .map(|found| owns(&url, attempt, &found).then_some(found).ok_or_else(|| sdk(Provider::Azure, "recover the Azure public address")(format!("{} belongs to another allocation", url.path()))))
        .transpose()
}

pub(in crate::compute) async fn assignment(
    manager: &ResourceManager,
    subscription: &str,
    interface: &str,
    config: Option<&str>,
    address: &Identity,
    attempt: Uuid,
    attach: bool,
) -> Result<Option<AzureReceipt>, VendorsError> {
    let provider = Provider::Azure;
    let nic = arm(subscription, interface, "Microsoft.Network", "networkInterfaces", NETWORK_API)?;
    let ip = arm(subscription, &address.id, "Microsoft.Network", "publicIPAddresses", NETWORK_API)?;
    let (response, reserved) = futures::join!(manager.send(Request::new(nic.clone(), Method::Get)), manager.get::<Resource<PublicIp>>(ip));
    let response = response.map_err(sdk(provider, "observe the Azure network interface"))?;
    let reserved = reserved?;
    let mut body: Value = read(response.body().as_ref()).map_err(sdk(provider, "read the Azure network interface"))?;
    let held = Resource::<NetworkInterface>::deserialize(&body).map_err(sdk(provider, "decode the Azure network interface"))?;
    let () = same_id(held.id.as_deref(), Some(interface)).then_some(()).ok_or_else(|| sdk(provider, "identify the Azure network interface")(interface.to_owned()))?;
    let reserved_properties = reserved
        .properties
        .as_ref()
        .filter(|properties| same_id(properties.resource_guid.as_deref(), Some(&address.immutable)) && same_id(reserved.id.as_deref(), Some(&address.id)))
        .ok_or_else(|| sdk(provider, "identify the Azure public address")(format!("{} differs from its recorded identity", address.id)))?;
    let selected = held
        .properties
        .as_ref()
        .into_iter()
        .flat_map(|properties| properties.ip_configurations.iter().enumerate())
        .filter(|(_, entry)| {
            config.is_none_or(|name| same_id(entry.name.as_deref(), Some(name)))
                && (attach || same_id(entry.properties.as_ref().and_then(|properties| properties.public_ip_address.as_ref()?.id.as_deref()), Some(&address.id)))
        })
        .at_most_one()
        .map_err(|_| sdk(provider, "select the Azure IP configuration")(format!("{interface} has multiple configurations matching {}", config.unwrap_or("any"))))?;
    let Some((index, selected)) = selected else {
        return match (attach, reserved_properties.ip_configuration.as_ref(), reserved_properties.nat_gateway.as_ref()) {
            (false, None, None) => Ok(None),
            _ => Err(sdk(provider, "select the Azure IP configuration")(format!("{interface} does not have a configuration for {}", address.id))),
        };
    };
    let configuration_name = selected.name.as_deref().ok_or_else(|| sdk(provider, "identify the Azure IP configuration")(format!("{interface} omitted the configuration name")))?;
    let attached = selected.properties.as_ref().ok_or_else(|| sdk(provider, "read the Azure IP configuration")(format!("{interface}/{configuration_name} omitted its properties")))?;
    let update = match (attach, attached.public_ip_address.as_ref().and_then(|value| value.id.as_deref())) {
        (true, Some(current)) if current.eq_ignore_ascii_case(&address.id) => return Ok(None),
        (false, Some(current)) if current.eq_ignore_ascii_case(&address.id) => None,
        (_, Some(current)) => return Err(sdk(provider, "change the Azure public address assignment")(format!("{interface}/{configuration_name} already uses {current}"))),
        (true, None)
            if reserved_properties.ip_configuration.is_none()
                && reserved_properties.nat_gateway.is_none()
                && reserved_properties.version.as_deref().zip(attached.private_ip_address_version.as_deref()).is_some_and(|(left, right)| left.eq_ignore_ascii_case(right))
                && reserved.location.as_deref().zip(held.location.as_deref()).is_some_and(|(left, right)| left.eq_ignore_ascii_case(right)) =>
            Some(json!({ "id": address.id })),
        (_, None) => return Err(sdk(provider, "change the Azure public address assignment")(format!("{} must match the interface's region, address family and current assignment", address.id))),
    };
    let etag = held.etag.as_deref().or_else(|| response.headers().get_optional_str(&ETAG)).ok_or_else(|| sdk(provider, "compare the Azure network interface")(format!("{interface} has no ETag")))?;
    let fields = body
        .pointer_mut(&format!("/properties/ipConfigurations/{index}/properties"))
        .and_then(Value::as_object_mut)
        .ok_or_else(|| sdk(provider, "read the Azure IP configuration")(format!("{interface}/{configuration_name} omitted its properties")))?;
    match update {
        Some(reference) => fields.insert("publicIPAddress".to_owned(), reference),
        None => fields.remove("publicIPAddress"),
    };
    let accepted = manager.mutate("change the Azure public address assignment", Method::Put, &nic, Some(Revision::Match(etag)), Some(attempt), Some(&body)).await?;
    receipt(&nic, &nic, &accepted, None, true).map(Some).map_err(VendorsError::unconfirmed)
}

fn address_url((subscription, group): (&str, &str), attempt: Uuid) -> Result<Url, VendorsError> {
    resource(subscription, &["resourceGroups", group, "providers", "Microsoft.Network", "publicIPAddresses", &format!("address-{}", attempt.simple())], NETWORK_API)
}
