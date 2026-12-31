use std::collections::BTreeMap;

use futures::future::join_all;
use oci_spec::image::Digest;
use zirbana::machine::Machine;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana_provisioning::record::Request;
use zirbana_state::records::Fingerprint;

use crate::DeploymentError;
use crate::application::image::ReleasedImage;
use crate::errors::refused;
use crate::operator::{Claimed, Context};
use crate::state::Snapshot;
use crate::state::release::{Contents, ReleaseVersion};
use crate::state::work::{Infrastructure, Outputs, Receipt};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Claimed<'_> {
    pub(super) async fn fetch_candidates(&self, machine: &Machine) -> Result<BTreeMap<Address, DeploymentError>, DeploymentError> {
        let (on, state) = (ComputeTarget::from(machine.id.clone()), Context::state(self).await?);
        let runs_here = |app: &Id<{ Kind::App }>| state.processes().any(|(process, replicas)| process.app == *app && replicas.stands_on(&on));
        let open = state.rolling_apps().filter(runs_here).filter_map(|app| Some((Address::from(&app), state.versions(&app).1.candidate?)));
        let fetching = open.map(async |(app, candidate)| {
            let artifacts = app.child(Segment::Artifacts);
            let fetched = async {
                let digest = self.run.bounded(async || self.fetch_image(&state, &candidate, machine).await).await?;
                self.record_images(&app.child(Segment::Release), candidate.contents.identity, &BTreeMap::from([(on.clone(), digest)])).await
            };
            fetched.await.err().map(|error| (artifacts.clone(), error))
        });
        Ok(join_all(fetching).await.into_iter().flatten().collect())
    }

    pub(super) async fn record_images(&self, release: &Address, identity: Fingerprint, images: &BTreeMap<ComputeTarget, Digest>) -> Result<(), DeploymentError> {
        let is_same = |request: &Request<Infrastructure>| request.work_of::<Contents>().is_some_and(|contents| contents.identity == identity);
        let recording = async |claimed: &Claimed<'_>| {
            let recorded = claimed.claim.record(release, |record| {
                if record.current.as_ref().is_some_and(is_same)
                    && let Some(Outputs::Release(running)) = record.outputs_mut().map(|outputs| &mut outputs.values)
                {
                    running.images.extend(images.clone());
                }
                if let Some(Receipt::Release(stage)) = record.open_mut().filter(|request| is_same(request)).and_then(|request| request.receipt.as_mut()) {
                    stage.running.images.extend(images.clone());
                }
            });
            Ok::<_, DeploymentError>(recorded.await?)
        };
        self.briefly([release], recording).await
    }

    async fn fetch_image(&self, state: &Snapshot, version: &ReleaseVersion<'_>, machine: &Machine) -> Result<Digest, DeploymentError> {
        let (registry, docker) = (self.registry()?, self.docker(machine, state).await?);
        let (platform, released) = (docker.daemon().await?.platform, ReleasedImage { project: &self.project, contents: version.contents, images: version.images, .. });
        let others = async |holder: &Id<{ Kind::Machine }>| Ok::<_, DeploymentError>(Some(self.docker(self.require(holder)?, state).await?.docker));
        let supply = released.supply(&registry, (machine.id.name(), &platform), Some(&docker), others).await?;
        let artifacts = Address::from(&version.contents.app.id).child(Segment::Artifacts);
        let lost = || refused(&artifacts, format!("no machine that answers has the image of its open release, and {}", released.unstored()));
        let image = supply.ok_or_else(lost)?.provide(&docker, &platform).await?;
        docker.acquire(&image, Some(&platform)).await?;
        Ok(image.digest)
    }
}
