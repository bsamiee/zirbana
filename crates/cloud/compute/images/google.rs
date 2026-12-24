use async_trait::async_trait;
use google_cloud_compute_v1::model::{self, image};
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Kind, Native, marks, zone_of};
use zirbana_accounts::google::Project;
use zirbana_accounts::{Observation, ProviderError, Refusal};

use super::Image;
use crate::disks::bytes;
use crate::disks::google::source;
use crate::hardware::architecture;
use crate::machines::Machine;
use crate::machines::google::PROVIDER;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind for Image {
    type Native = model::Image;

    async fn body(project: &Project, _: &str, machine: &Observation<Machine>, owner: Uuid) -> Result<model::Image, ProviderError> {
        let boot = machine.observed.disks.iter().find(|disk| disk.boot).and_then(|disk| disk.id.as_deref());
        let boot = boot.ok_or_else(|| PROVIDER.refuse(&machine.identity.id, Refusal::Unsupported("an image needs a persistent boot disk")))?;
        Ok(model::Image::new().set_source_disk(source(project, zone_of(project, &machine.location)?, boot)).set_labels(marks(owner)))
    }

    async fn observe(_: &Project, native: model::Image) -> Result<Observation<Self>, ProviderError> {
        let named = native.architecture.as_ref().filter(|arch| **arch != image::Architecture::Unspecified);
        let observed = Self {
            architecture: named.and_then(image::Architecture::name).map(architecture),
            minimum_disk_bytes: bytes(native.disk_size_gb),
            created_at: native.creation_timestamp.as_deref().and_then(|at| at.parse().ok()),
        };
        Ok(Observation {
            failure: (native.status == Some(image::Status::Failed)).then(|| "capturing the Compute Engine image failed".to_owned()),
            ..native.observation(native.status == Some(image::Status::Ready), observed)?
        })
    }
}
