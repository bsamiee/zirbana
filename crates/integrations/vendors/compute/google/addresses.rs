use google_cloud_compute_v1::client::{Addresses, Instances};
use google_cloud_compute_v1::model::{AccessConfig, Address, Instance, Operation, access_config, address};
use google_cloud_gax::options::RequestOptionsBuilder;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_document::provider::google::Compute;

use super::storage::{owned_name, recovered};
use super::{GoogleReceipt, receipt, resource};
use crate::account::Provider;
use crate::compute::ALLOCATION_LABEL;
use crate::error::{VendorsError, sdk};

pub(super) async fn reserve(client: &Addresses, project: &str, region: &str, mut address: Address, identity: Uuid) -> Result<(String, Operation), VendorsError> {
    let name = owned_name(identity);
    address.labels.insert(ALLOCATION_LABEL.to_owned(), identity.to_string());
    client
        .insert()
        .set_project(project)
        .set_region(region)
        .set_request_id(identity.to_string())
        .with_idempotency(true)
        .set_body(address.set_name(&name))
        .send()
        .await
        .map(|operation| (name, operation))
        .map_err(sdk(Provider::Google, "reserve the Compute Engine address"))
        .map_err(VendorsError::mutation)
}

pub(super) async fn recover(client: &Addresses, project: &str, region: &str, identity: Uuid) -> Result<Option<Address>, VendorsError> {
    let name = owned_name(identity);
    let found = client.get().set_project(project).set_region(region).set_address(&name).send().await;
    recovered(found, identity, "recover the Compute Engine address", |address| address.name.as_deref() == Some(&name) && address.labels.get(ALLOCATION_LABEL) == Some(&identity.to_string()))
}

fn ipv4(address: &Address) -> Result<String, VendorsError> {
    address
        .address
        .as_deref()
        .and_then(|ip| ip.parse::<core::net::Ipv4Addr>().ok())
        .ok_or_else(|| sdk(Provider::Google, "read the reserved Compute Engine IPv4 address")(address.name.as_deref().unwrap_or("unnamed address").to_owned()))
        .map(|ip| ip.to_string())
}

pub(super) async fn associate(client: &Instances, spec: &Compute, id: &str, current: &Instance, interface: &str, address: &Address, identity: Uuid) -> Result<Option<GoogleReceipt>, VendorsError> {
    let provider = Provider::Google;
    let address_ip = ipv4(address)?;
    let () = matches!(address.address_type, None | Some(address::AddressType::External))
        .then_some(())
        .ok_or_else(|| sdk(provider, "associate the reserved Compute Engine address")(format!("{address_ip} is not an external address")))?;
    let interface_state =
        current.network_interfaces.iter().find(|nic| nic.name.as_deref() == Some(interface)).ok_or_else(|| sdk(provider, "read the Compute Engine network interface")(format!("{id}/{interface}")))?;
    match interface_state.access_configs.as_slice() {
        [config] if config.nat_ip.as_deref() == Some(address_ip.as_str()) => Ok(None),
        [] if address.users.is_empty() && matches!(address.status, None | Some(address::Status::Reserved)) => {
            let config = AccessConfig::new()
                .set_type(access_config::Type::OneToOneNat)
                .set_nat_ip(address_ip)
                .set_or_clear_network_tier(address.network_tier.as_ref().and_then(address::NetworkTier::name).map(access_config::NetworkTier::from));
            client
                .add_access_config()
                .set_project(&spec.project)
                .set_zone(&spec.zone)
                .set_instance(id)
                .set_network_interface(interface)
                .set_request_id(identity.to_string())
                .with_idempotency(true)
                .set_body(config)
                .send()
                .await
                .map_err(sdk(provider, "associate the reserved Compute Engine address"))
                .map_err(VendorsError::mutation)
                .and_then(|operation| receipt(id.to_owned(), &operation, current.id, identity).map(Some).map_err(VendorsError::unconfirmed))
        }
        _ => Err(sdk(provider, "associate the reserved Compute Engine address")(format!("{id}/{interface} or {address_ip} already has a different association or is not reserved"))),
    }
}

pub(super) async fn disassociate(
    client: &Instances,
    spec: &Compute,
    id: &str,
    current: &Instance,
    interface: Option<&str>,
    address: &Address,
    identity: Uuid,
) -> Result<Option<GoogleReceipt>, VendorsError> {
    let provider = Provider::Google;
    let ip = ipv4(address)?;
    let fail = |reason| sdk(provider, "disassociate the Compute Engine address")(reason);
    let selected = current
        .network_interfaces
        .iter()
        .flat_map(|nic| nic.access_configs.iter().filter(|config| config.nat_ip.as_deref() == Some(ip.as_str())).map(move |config| (nic, config)))
        .at_most_one()
        .map_err(|_| fail(format!("{ip} appears at multiple interfaces of {id}")))?;
    let Some((nic, configuration)) = selected else {
        let detached = address.users.iter().all(|user| current.self_link.as_deref().is_some_and(|self_link| resource(spec, user) == resource(spec, self_link)));
        return detached.then_some(None).ok_or_else(|| fail(format!("{ip} is still associated with another resource")));
    };
    let (network_interface, name) = nic
        .name
        .as_deref()
        .filter(|&candidate| interface.is_none_or(|expected| expected == candidate))
        .zip(configuration.name.as_deref())
        .ok_or_else(|| fail(format!("{id} has {ip} on a different interface or omitted its access configuration name")))?;
    client
        .delete_access_config()
        .set_project(&spec.project)
        .set_zone(&spec.zone)
        .set_instance(id)
        .set_network_interface(network_interface)
        .set_access_config(name)
        .set_request_id(identity.to_string())
        .with_idempotency(true)
        .send()
        .await
        .map_err(sdk(provider, "disassociate the Compute Engine address"))
        .map_err(VendorsError::mutation)
        .and_then(|operation| receipt(id.to_owned(), &operation, current.id, identity).map(Some).map_err(VendorsError::unconfirmed))
}
