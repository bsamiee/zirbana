use core::net::IpAddr;
use core::num::NonZero;

use bytesize::MIB;
use itertools::Itertools;
use serde::Deserialize;
use zirbana_document::hostinger::Vps;

use super::Instance;
use crate::capacity::Hardware;
use crate::{Provider, VendorsError, client, requested, sdk};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Deserialize)]
struct VirtualMachine {
    id: NonZero<u64>,
    state: String,
    plan: String,
    cpus: Option<i64>,
    memory: Option<i64>,
    data_center_id: Option<NonZero<u64>>,
    ipv4: Option<Vec<Address>>,
    ipv6: Option<Vec<Address>>,
}

#[derive(Deserialize)]
struct Address {
    address: Option<IpAddr>,
}

#[derive(Deserialize)]
struct Plan {
    id: Option<String>,
    name: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn observe(spec: &Vps, id: &str, token: &str) -> Result<Instance, VendorsError> {
    let provider = Provider::Hostinger;
    let id = id.parse::<NonZero<u64>>().map_err(sdk(provider, "read the VPS ID"))?;
    let client = client()?;
    let vm: VirtualMachine = requested(provider, client.get(format!("https://developers.hostinger.com/api/vps/v1/virtual-machines/{id}")).bearer_auth(token)).await?;
    let () = (vm.id == id).then_some(()).ok_or_else(|| sdk(provider, "match the VPS ID")(format!("requested VPS {id}, received {}", vm.id)))?;
    let region = vm.data_center_id.ok_or_else(|| sdk(provider, "read the VPS location")(format!("VPS {id} did not report its data center ID")))?;
    let () = match spec.data_center {
        Some(expected) if expected != region => Err(sdk(provider, "match the VPS data center")(format!("VPS {id} is in {region}, expected {expected}"))),
        _ => Ok(()),
    }?;
    let plans: Vec<Plan> = requested(provider, client.get("https://developers.hostinger.com/api/billing/v1/catalog").query(&[("category", "VPS")]).bearer_auth(token)).await?;
    let size = plans
        .into_iter()
        .filter_map(|plan| {
            let billing_id = plan.id?;
            (!billing_id.is_empty() && (billing_id == vm.plan || plan.name.as_deref() == Some(vm.plan.as_str()))).then_some(billing_id)
        })
        .unique()
        .exactly_one()
        .map_err(|_| sdk(provider, "read the VPS plan ID")(format!("{} does not identify one VPS billing catalog item", vm.plan)))?;
    let public = vm.ipv4.into_iter().chain(vm.ipv6).flatten().filter_map(|address| address.address).unique().collect();
    let running = vm.state == "running";
    Ok(Instance {
        id: vm.id.to_string(),
        state: vm.state,
        running,
        region: region.to_string(),
        zone: None,
        size,
        hardware: Hardware {
            vcpus: vm.cpus.and_then(|cpus| u32::try_from(cpus).ok()).filter(|&cpus| cpus > 0),
            memory_bytes: vm.memory.and_then(|memory| u64::try_from(memory).ok()?.checked_mul(MIB)).filter(|&bytes| bytes > 0),
            ..Hardware::default()
        },
        public,
        private: Vec::new(),
    })
}
