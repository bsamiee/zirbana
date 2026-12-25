use async_trait::async_trait;
use google_cloud_compute_v1::model::{self, image};
use uuid::Uuid;
use zirbana_accounts::compute_engine::{Native, marks, zone_of};
use zirbana_accounts::google::Project;
use zirbana_accounts::{Kind, Observation, Owner, ProviderError, Refusal, Submission};

use super::{Image, check_stopped};
use crate::disks::bytes;
use crate::disks::google::source;
use crate::hardware::architecture;
use crate::machines::Machine;
use crate::machines::google::PROVIDER;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Project> for Image {
    type Native = model::Image;

    const ENDPOINT: &'static str = "resource";

    async fn create(project: &Project, machine: &Observation<Machine>, owner: Uuid) -> Result<Submission, ProviderError> {
        let id = &machine.identity.id;
        check_stopped(machine, PROVIDER)?;
        let boot = machine.observed.disks.iter().find(|disk| disk.boot).and_then(|disk| disk.id.as_deref());
        let boot = boot.ok_or_else(|| PROVIDER.refuse(id, Refusal::Unsupported("an image needs a persistent boot disk")))?;
        let image = model::Image::new().set_source_disk(source(project, zone_of(project, &machine.location)?, boot)).set_labels(marks(owner));
        project.insert(Owner::name(<Self as Kind<Project>>::ENDPOINT, owner), image).await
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
