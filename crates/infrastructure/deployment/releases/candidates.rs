use std::collections::BTreeMap;

use futures::future::join_all;
use futures::{StreamExt, stream};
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
use crate::state::release::{Contents, ReleaseVersion, RolloutStage, Running};
use crate::state::work::{self, Infrastructure};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Claimed<'_> {
    pub(super) async fn fetch_candidates(&self, machine: &Machine) -> Result<BTreeMap<Address, DeploymentError>, DeploymentError> {
        let (on, state) = (ComputeTarget::from(machine.id.clone()), Context::state(self).await?);
        let runs_here = |app: &Id<{ Kind::App }>| {
            let owner = Address::from(app);
            let mut replicas = state.replicas.iter().filter(|(process, _)| owner.contains(process));
            replicas.any(|(_, replicas)| replicas.places.contains_key(&on) || replicas.members.values().any(|member| member.on == on))
        };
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
        let joined = |known: &BTreeMap<ComputeTarget, Digest>| known.iter().chain(images).map(|(on, digest)| (on.clone(), digest.clone())).collect::<BTreeMap<_, _>>();
        let recording = async |claimed: &Claimed<'_>| {
            let recorded = claimed.claim.record(release, |record| {
                let running = record.current.as_ref().filter(|request| is_same(request)).and_then(Running::read).cloned();
                if let Some((running, outputs)) = running.zip(record.outputs_mut()) {
                    outputs.values = work::Outputs::Release(Running { images: joined(&running.images), ..running });
                }
                if let Some(open) = record.latest.as_mut().filter(|request| request.outcome.is_none() && is_same(request))
                    && let Some(stage) = open.receipt_of::<Contents>().cloned()
                {
                    open.receipt = Some(RolloutStage { images: joined(&stage.images), ..stage }.into());
                }
            });
            Ok::<_, DeploymentError>(recorded.await?)
        };
        self.briefly([release], format_args!("record the images of {release}"), recording).await
    }

    async fn fetch_image(&self, state: &Snapshot, version: &ReleaseVersion<'_>, machine: &Machine) -> Result<Digest, DeploymentError> {
        let (registry, docker) = (self.registry()?, self.docker(machine, state).await?);
        let (platform, released) = (docker.daemon().await?.platform, ReleasedImage::new(&registry, &self.project, version.contents, version.images));
        let holders = released.holders(machine.id.name()).map(async |holder| Ok((holder.name().clone(), self.docker(self.require(holder)?, state).await?.docker)));
        let supply = released.supply(machine.id.name(), Some(&docker), &platform, stream::iter(holders).buffered(1)).await?;
        let unstored = |reason| refused(&Address::from(&version.contents.app.id).child(Segment::Artifacts), format!("no machine that answers has the image of its open release, and {reason}"));
        let image = supply.map_err(unstored)?.provide(&docker, &platform).await?;
        docker.acquire(&image, Some(&platform)).await?;
        Ok(image.digest)
    }
}
