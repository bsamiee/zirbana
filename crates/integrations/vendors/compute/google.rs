use core::net::IpAddr;

use futures::future::join;
use google_cloud_auth::credentials::Credentials;
use google_cloud_compute_v1::client::{Instances, Zones};
use google_cloud_compute_v1::model::instance::Status;
use itertools::{Either, Itertools};
use zirbana_document::google::Compute;

use super::Instance;
use crate::capacity::{Hardware, google};
use crate::{Provider, VendorsError, sdk};

// --- [OPERATIONS] -----------------------------------------------------------------------

pub(super) async fn observe(spec: &Compute, id: &str, credential: Credentials) -> Result<Instance, VendorsError> {
    let provider = Provider::Google;
    let instances = Instances::builder().with_credentials(credential.clone()).build().await.map_err(sdk(provider, "open the Compute Engine Instances client"))?;
    let found = instances.get().set_project(&spec.project).set_zone(&spec.zone).set_instance(id).send().await.map_err(sdk(provider, "read the Compute Engine instance"))?;
    let missing = |field| sdk(provider, "read Compute Engine instance details")(format!("{id} has no {field}"));
    let () = (found.name.as_deref() == Some(id)).then_some(()).ok_or_else(|| missing("matching instance name"))?;
    let name = |link: Option<&str>| link?.rsplit('/').next().filter(|name| !name.is_empty()).map(str::to_owned);
    let zone = name(found.zone.as_deref()).ok_or_else(|| missing("zone"))?;
    let instance_id = found.id.ok_or_else(|| missing("numeric instance ID"))?;
    let size = name(found.machine_type.as_deref()).ok_or_else(|| missing("machine type"))?;
    let status = found.status.as_ref().ok_or_else(|| missing("status"))?;
    let state = status.name().ok_or_else(|| missing("status name"))?.to_owned();
    let location = async {
        let zones = Zones::builder().with_credentials(credential.clone()).build().await.map_err(sdk(provider, "open the Compute Engine Zones client"))?;
        zones.get().set_project(&spec.project).set_zone(&zone).send().await.map_err(sdk(provider, "read the Compute Engine instance's zone"))
    };
    let (location, machine_type) = join(location, google::specification(credential.clone(), &spec.project, &zone, &size)).await;
    let location = location?;
    let region = name(location.region.as_deref()).ok_or_else(|| missing("region"))?;
    let external = found
        .network_interfaces
        .iter()
        .flat_map(|nic| nic.access_configs.iter().chain(&nic.ipv_6_access_configs))
        .flat_map(|config| config.nat_ip.as_deref().into_iter().chain(config.external_ipv_6.as_deref()));
    let internal = found.network_interfaces.iter().flat_map(|nic| nic.network_ip.as_deref().into_iter().chain(nic.ipv_6_address.as_deref()));
    let addresses = external
        .map(Either::Left)
        .chain(internal.map(Either::Right))
        .filter(|ip| !ip.as_ref().into_inner().is_empty())
        .map(|ip| ip.map_either(str::parse::<IpAddr>, str::parse::<IpAddr>).factor_err())
        .collect::<Result<Vec<_>, _>>()
        .map_err(sdk(provider, "decode a Compute Engine instance address"))?;
    let (public, private) = addresses.into_iter().unique().partition_map(core::convert::identity);
    let hardware = machine_type
        .and_then(|machine_type| machine_type.ok_or_else(|| VendorsError::MissingOffering { provider, sku: size.clone(), location: zone.clone() }))
        .as_ref()
        .map_or_else(Hardware::unread, google::hardware);
    let gpus = match found.guest_accelerators.as_slice() {
        [] => hardware.gpus,
        cards => cards.iter().try_fold(0_u32, |total, device| total.checked_add(device.accelerator_count?.try_into().ok()?)),
    };
    let vcpus = found.advanced_machine_features.as_ref().map_or(hardware.vcpus, |features| match (features.visible_core_count, features.threads_per_core) {
        (None, None) => hardware.vcpus,
        (Some(cores), Some(threads)) => u32::try_from(cores).ok()?.checked_mul(threads.try_into().ok()?).filter(|&cpus| cpus > 0),
        _ => None,
    });
    Ok(Instance { id: instance_id.to_string(), state, running: status == &Status::Running, region, zone: Some(zone), size, hardware: Hardware { vcpus, gpus, ..hardware }, public, private })
}
