use core::net::IpAddr;

use azure_mgmt_compute::models::VirtualMachine;
use azure_mgmt_network::models::{NetworkInterface, PublicIpAddress};
use futures::future::{join, join_all};
use itertools::Itertools as _;
use serde_json::Value;

use super::Instance;
use crate::azure::{ResourceManager, resource};
use crate::capacity::{Hardware, azure};
use crate::{Provider, VendorsError, sdk};

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn related<T>(operation: &'static str, requests: impl IntoIterator<Item = impl Future<Output = Result<T, VendorsError>>>) -> Result<Vec<T>, VendorsError> {
    let (values, mut failures): (Vec<_>, Vec<_>) = join_all(requests).await.into_iter().partition_result();
    match failures.pop() {
        None => Ok(values),
        Some(error) if failures.is_empty() => Err(error),
        Some(last) => Err(sdk(Provider::Azure, operation)(failures.into_iter().chain([last]).format("; ").to_string())),
    }
}

pub(super) async fn observe(spec: &zirbana_document::azure::VirtualMachine, id: &str, manager: &ResourceManager) -> Result<Instance, VendorsError> {
    let network_version = "2026-03-01";
    let arm = |identifier: &str, namespace: &str, kind: &str, version: &str| {
        let parts = identifier.split('/').collect::<Vec<_>>();
        match parts.as_slice() {
            ["", subscriptions, subscription, groups, group, providers, actual_namespace, actual_kind, name]
                if subscriptions.eq_ignore_ascii_case("subscriptions")
                    && groups.eq_ignore_ascii_case("resourceGroups")
                    && providers.eq_ignore_ascii_case("providers")
                    && subscription.eq_ignore_ascii_case(&spec.subscription)
                    && actual_namespace.eq_ignore_ascii_case(namespace)
                    && actual_kind.eq_ignore_ascii_case(kind)
                    && !matches!(*group, "" | "." | "..")
                    && !matches!(*name, "" | "." | "..") =>
                resource(subscription, &[groups, group, providers, actual_namespace, actual_kind, name], version),
            _ => Err(sdk(Provider::Azure, "resolve the ARM resource ID")(format!("{identifier} does not identify a {namespace}/{kind} resource in subscription {}", spec.subscription))),
        }
    };
    let missing = |field| sdk(Provider::Azure, "read the virtual machine")(format!("{id} did not report {field}"));
    let mut url = arm(id, "Microsoft.Compute", "virtualMachines", "2026-04-01")?;
    url.query_pairs_mut().append_pair("$expand", "instanceView");
    let vm: VirtualMachine = manager.get(url).await?;
    let () = vm.resource.id.as_deref().filter(|held| held.eq_ignore_ascii_case(id)).map(|_| ()).ok_or_else(|| missing("the requested resource ID"))?;
    let machine = vm.properties.ok_or_else(|| missing("its properties"))?;
    let immutable_id = machine.vm_id.filter(|identifier| !identifier.is_empty()).ok_or_else(|| missing("its immutable VM ID"))?;
    let state = machine
        .instance_view
        .as_ref()
        .into_iter()
        .flat_map(|view| &view.statuses)
        .filter_map(|status| status.code.as_deref()?.strip_prefix("PowerState/"))
        .filter(|state| !state.is_empty())
        .unique()
        .exactly_one()
        .map_err(|_| missing("a single power state"))?;
    let profile = machine.hardware_profile.ok_or_else(|| missing("its hardware profile"))?;
    let size = profile.vm_size.ok_or_else(|| missing("its VM size"))?;
    let size = match serde_json::to_value(size).map_err(sdk(Provider::Azure, "read the VM size"))? {
        Value::String(size) if !size.is_empty() => Ok(size),
        _ => Err(missing("its VM size")),
    }?;
    let interfaces = machine
        .network_profile
        .into_iter()
        .flat_map(|network| network.network_interfaces)
        .sorted_by_key(|reference| reference.properties.as_ref().is_none_or(|properties| properties.primary != Some(true)))
        .map(|reference| reference.sub_resource.id.ok_or_else(|| missing("an attached network interface's resource ID")))
        .collect::<Result<Vec<_>, _>>()?;
    let interfaces = related(
        "read attached virtual machine network interfaces",
        interfaces.into_iter().unique().map(async |identifier| manager.get::<NetworkInterface>(arm(&identifier, "Microsoft.Network", "networkInterfaces", network_version)?).await),
    );
    let region = vm.resource.location;
    let zone = vm.zones.into_iter().next();
    let (interfaces, sku) = join(interfaces, azure::sku(manager, &spec.subscription, &region, &size)).await;
    let hardware = sku.as_ref().map_or_else(Hardware::unread, |offering| azure::hardware(offering, &region, zone.as_deref()).0);
    let vcpus = match profile.vm_size_properties.and_then(|details| details.v_cp_us_available) {
        Some(count) => u32::try_from(count).ok().filter(|&count| count > 0),
        None => hardware.vcpus,
    };
    let configurations = interfaces?
        .into_iter()
        .filter_map(|interface| interface.properties)
        .flat_map(|properties| properties.ip_configurations.into_iter().filter_map(|configuration| configuration.properties).sorted_by_key(|configuration| configuration.primary != Some(true)))
        .collect::<Vec<_>>();
    let parse = |address: &str| address.parse::<IpAddr>().map_err(sdk(Provider::Azure, "read an assigned IP address"));
    let private =
        configurations.iter().filter_map(|configuration| configuration.private_ip_address.as_deref()).filter(|address| !address.contains('/')).unique().map(parse).collect::<Result<Vec<_>, _>>()?;
    let public = configurations
        .into_iter()
        .filter_map(|configuration| configuration.public_ip_address)
        .map(|address| address.resource.id.ok_or_else(|| missing("an attached public IP address's resource ID")))
        .collect::<Result<Vec<_>, _>>()?;
    let public = related(
        "read virtual machine public IP resources",
        public.into_iter().unique().map(async |identifier| {
            let address: PublicIpAddress = manager.get(arm(&identifier, "Microsoft.Network", "publicIPAddresses", network_version)?).await?;
            address.properties.and_then(|properties| properties.ip_address).as_deref().map(parse).transpose()
        }),
    )
    .await?
    .into_iter()
    .flatten()
    .unique()
    .collect();
    Ok(Instance { id: immutable_id, state: state.to_owned(), running: state == "running", region, zone, size, hardware: Hardware { vcpus, ..hardware }, public, private })
}
