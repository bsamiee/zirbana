use azure_core::http::poller::PollerStatus;
use serde::Deserialize;
use serde_json::Value;

use super::Reference;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VirtualMachine {
    pub vm_id: Option<String>,
    pub provisioning_state: Option<PollerStatus>,
    pub hardware_profile: Option<Hardware>,
    pub network_profile: Option<Network>,
    pub storage_profile: Option<Storage>,
    pub instance_view: Option<InstanceView>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Hardware {
    #[serde(rename = "vmSize")]
    pub name: Option<String>,
    #[serde(rename = "vmSizeProperties")]
    pub details: Option<Size>,
}

#[derive(Deserialize)]
pub(crate) struct Size {
    #[serde(rename = "vCPUsAvailable")]
    pub vcpus_available: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Network {
    #[serde(default)]
    pub network_interfaces: Vec<Interface>,
}

#[derive(Deserialize)]
pub(crate) struct Interface {
    pub id: Option<String>,
    pub properties: Option<InterfaceSettings>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InterfaceSettings {
    pub primary: Option<bool>,
    pub delete_option: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Storage {
    pub os_disk: Option<BootDisk>,
    #[serde(default)]
    pub data_disks: Vec<DataDisk>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BootDisk {
    pub managed_disk: Option<Reference>,
    pub delete_option: Option<String>,
    pub diff_disk_settings: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DataDisk {
    pub lun: i32,
    pub managed_disk: Option<Reference>,
    pub delete_option: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct InstanceView {
    #[serde(default)]
    pub statuses: Vec<Status>,
}

#[derive(Deserialize)]
pub(crate) struct Status {
    pub code: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Volume {
    pub unique_id: Option<String>,
    pub provisioning_state: Option<PollerStatus>,
    #[serde(rename = "diskSizeGB")]
    pub disk_size_gb: Option<i32>,
    pub disk_size_bytes: Option<u64>,
    pub creation_data: Option<DiskSource>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DiskSource {
    pub create_option: Option<String>,
    pub source_resource_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Image {
    pub source_virtual_machine: Option<Reference>,
    pub provisioning_state: Option<PollerStatus>,
}
