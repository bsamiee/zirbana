use std::collections::BTreeMap;

use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{ArchitectureType, GpuInfo, Image, InstanceType, InstanceTypeInfo, MemoryInfo, ProcessorInfo, UsageClassType, VCpuInfo};
use bytesize::GIB;
use futures::future::join_all;
use zirbana_accounts::aws::{Account, read_error};
use zirbana_accounts::{Location, Provider, ProviderError, Refusal};

use super::{Hardware, architecture};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn instance_type(account: &Account, region: &str, name: &str) -> Result<Option<InstanceTypeInfo>, ProviderError> {
    let read = async || {
        let client = Client::new(&account.at(&Location { region: Some(region.to_owned()), zone: None }));
        Ok(instance_types(&client, vec![name.into()]).await?.into_values().next())
    };
    account.cache.get(&format!("{region}/{name}"), read).await
}

pub(crate) async fn instance_types(client: &Client, names: Vec<InstanceType>) -> Result<BTreeMap<String, InstanceTypeInfo>, ProviderError> {
    let batches = names.chunks(100).map(async |batch| client.describe_instance_types().set_instance_types(Some(batch.to_vec())).include_unsupported_in_region(true).send().await);
    let answers = join_all(batches).await.into_iter().collect::<Result<Vec<_>, _>>().map_err(read_error("describe the EC2 instance types"))?;
    Ok(answers.into_iter().flat_map(|answer| answer.instance_types.unwrap_or_default()).filter_map(|spec| Some((spec.instance_type()?.as_str().to_owned(), spec))).collect())
}

pub(crate) fn sells_on_demand(spec: &InstanceTypeInfo) -> bool {
    let is_mac = spec.processor_info().is_some_and(|info| info.supported_architectures().iter().any(|arch| matches!(arch, ArchitectureType::Arm64Mac | ArchitectureType::X8664Mac)));
    spec.supported_in_region() != Some(false) && !is_mac && spec.supported_usage_classes().contains(&UsageClassType::OnDemand)
}

pub(crate) fn hardware(spec: &InstanceTypeInfo) -> Hardware {
    Hardware {
        gpus: spec.gpu_info().into_iter().flat_map(GpuInfo::gpus).try_fold(0_u32, |total, gpu| total.checked_add(gpu.logical_gpu_count().or(gpu.count())?.try_into().ok()?)),
        architectures: spec.processor_info().into_iter().flat_map(ProcessorInfo::supported_architectures).map(|arch| architecture(arch.as_str())).collect(),
        ..Hardware::sized(spec.v_cpu_info().and_then(VCpuInfo::default_v_cpus), spec.memory_info().and_then(MemoryInfo::size_in_mib))
    }
}

pub(crate) fn vcpus(spec: &InstanceTypeInfo) -> Option<u64> { spec.v_cpu_info()?.default_v_cpus()?.try_into().ok() }

// --- [IMAGES]

pub(crate) async fn boot_image(account: &Account, id: &str) -> Result<Image, ProviderError> {
    let read = async || {
        let images = Client::new(account.config()).describe_images().image_ids(id).send().await.map_err(read_error("read the EC2 boot image"))?;
        images.images.unwrap_or_default().into_iter().next().ok_or_else(|| Provider::Aws.refuse(id, Refusal::Absent))
    };
    account.cache.get(id, read).await
}

pub(crate) fn root_bytes(image: &Image) -> Option<u64> {
    let root = image.block_device_mappings().iter().find(|mapping| mapping.device_name() == image.root_device_name())?;
    u64::try_from(root.ebs()?.volume_size()?).ok()?.checked_mul(GIB)
}
