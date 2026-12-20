use azure_core::http::headers::{CONTENT_TYPE, HeaderName, IF_MATCH};
use azure_core::http::{Method, Request, Url};
use azure_mgmt_network::models::{IpAllocationMethod, NetworkInterface, PublicIpAddress, Resource};
use itertools::Itertools;
use uuid::Uuid;

use super::storage::{create, observed, owns, tags};
use super::{NETWORK_API, Receipt, ResourceManager, arm, receipt};
use crate::account::Provider;
use crate::azure::resource;
use crate::compute::assets::Identity;
use crate::error::{VendorsError, sdk};

pub async fn reserve(manager: &ResourceManager, location: (&str, &str), mut settings: PublicIpAddress, identity: Uuid) -> Result<Receipt, VendorsError> {
    let url = address_url(location, identity)?;
    let () = settings
        .properties
        .as_ref()
        .filter(|properties| properties.public_ip_allocation_method == Some(IpAllocationMethod::Static))
        .map(|_| ())
        .ok_or_else(|| sdk(Provider::Azure, "reserve the Azure public address")("the address must use static allocation"))?;
    match recover(manager, location, identity).await? {
        Some(current)
            if current.resource.location == settings.resource.location
                && current.sku == settings.sku
                && current.properties.as_ref().zip(settings.properties.as_ref()).is_some_and(|(current, desired)| {
                    current.public_ip_address_version == desired.public_ip_address_version && current.public_ip_allocation_method == desired.public_ip_allocation_method
                }) =>
            Ok(observed(&url)),
        Some(_) => Err(sdk(Provider::Azure, "reserve the Azure public address")(format!("{} already has a different location, address family, SKU or allocation method", url.path()))),
        None => {
            settings.resource.tags = Some(tags(settings.resource.tags, identity));
            create(manager, &url, &settings, identity).await
        }
    }
}

pub async fn recover(manager: &ResourceManager, location: (&str, &str), identity: Uuid) -> Result<Option<PublicIpAddress>, VendorsError> {
    let url = address_url(location, identity)?;
    manager
        .find::<PublicIpAddress>(&url)
        .await?
        .map(|found| {
            owns(&url, identity, found.resource.id.as_deref(), found.resource.tags.as_ref())
                .then_some(found)
                .ok_or_else(|| sdk(Provider::Azure, "recover the Azure public address")(format!("{} belongs to another allocation", url.path())))
        })
        .transpose()
}

pub(in crate::compute) async fn assignment(
    manager: &ResourceManager,
    subscription: &str,
    interface: &str,
    config: Option<&str>,
    address: &Identity,
    identity: Uuid,
    attach: bool,
) -> Result<Option<Receipt>, VendorsError> {
    let provider = Provider::Azure;
    let nic = arm(subscription, interface, "Microsoft.Network", "networkInterfaces", NETWORK_API)?;
    let ip = arm(subscription, &address.id, "Microsoft.Network", "publicIPAddresses", NETWORK_API)?;
    let (held, reserved) = futures::future::join(manager.get::<NetworkInterface>(nic.clone()), manager.get::<PublicIpAddress>(ip)).await;
    let (mut held, reserved) = (held?, reserved?);
    let () = reserved
        .properties
        .as_ref()
        .and_then(|properties| properties.resource_guid.as_deref())
        .filter(|guid| guid.eq_ignore_ascii_case(&address.immutable))
        .and_then(|_| reserved.resource.id.as_deref())
        .filter(|id| id.eq_ignore_ascii_case(&address.id))
        .map(|_| ())
        .ok_or_else(|| sdk(provider, "identify the Azure public address")(format!("{} differs from its recorded identity", address.id)))?;
    let address = address.id.as_str();
    let etag = held.etag.clone().ok_or_else(|| sdk(provider, "compare the Azure network interface")(format!("{interface} has no ETag")))?;
    let selected = held
        .properties
        .as_mut()
        .into_iter()
        .flat_map(|properties| properties.ip_configurations.iter_mut())
        .filter(|entry| {
            config.is_none_or(|name| entry.name.as_deref() == Some(name))
                && (attach || entry.properties.as_ref().and_then(|properties| properties.public_ip_address.as_ref()?.resource.id.as_deref()).is_some_and(|held| held.eq_ignore_ascii_case(address)))
        })
        .at_most_one()
        .map_err(|_| sdk(provider, "select the Azure IP configuration")(format!("{interface} has multiple configurations matching {config:?}")))?;
    let Some(selected) = selected else {
        return match (attach, reserved.properties.as_ref().and_then(|properties| properties.ip_configuration.as_ref())) {
            (false, None) => Ok(None),
            _ => Err(sdk(provider, "select the Azure IP configuration")(format!("{interface} does not have a configuration for {address}"))),
        };
    };
    let config = selected.name.as_deref().ok_or_else(|| sdk(provider, "identify the Azure IP configuration")(format!("{interface} omitted the configuration name")))?;
    let attached = selected.properties.as_mut().ok_or_else(|| sdk(provider, "read the Azure IP configuration")(format!("{interface}/{config} omitted its properties")))?;
    match (attach, attached.public_ip_address.as_ref().and_then(|address| address.resource.id.as_deref())) {
        (true, Some(existing)) if existing.eq_ignore_ascii_case(address) => return Ok(None),
        (false, Some(existing)) if existing.eq_ignore_ascii_case(address) => attached.public_ip_address = None,
        (_, Some(existing)) => return Err(sdk(provider, "change the Azure public address assignment")(format!("{interface}/{config} already uses {existing}"))),
        (true, None)
            if reserved
                .properties
                .as_ref()
                .is_some_and(|properties| properties.ip_configuration.is_none() && properties.nat_gateway.is_none() && properties.public_ip_address_version == attached.private_ip_address_version)
                && reserved.resource.location == held.resource.location =>
        {
            attached.public_ip_address = Some(PublicIpAddress { resource: Resource { id: Some(address.to_owned()), ..Resource::new() }, ..PublicIpAddress::new() });
        }
        (_, None) => return Err(sdk(provider, "change the Azure public address assignment")(format!("{address} must match the interface's region, address family and current assignment"))),
    }
    let mut request = Request::new(nic.clone(), Method::Put);
    request.insert_header(CONTENT_TYPE, "application/json");
    request.insert_header(IF_MATCH, etag);
    request.insert_header(HeaderName::from_static("x-ms-client-request-id"), identity.to_string());
    request.set_json(&held).map_err(sdk(provider, "encode the Azure network interface update"))?;
    let response = manager.send(request).await.map_err(sdk(provider, "change the Azure public address assignment"))?;
    receipt(&nic, &nic, &response, None, true).map(Some)
}

fn address_url((subscription, group): (&str, &str), identity: Uuid) -> Result<Url, VendorsError> {
    resource(subscription, &["resourceGroups", group, "providers", "Microsoft.Network", "publicIPAddresses", &format!("address-{}", identity.simple())], NETWORK_API)
}
