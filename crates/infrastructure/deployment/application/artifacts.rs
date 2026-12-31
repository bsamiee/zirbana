use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use nonempty_collections::{NEVec, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use zirbana::app::App;
use zirbana::names::Name;
use zirbana::reference::ComputeTarget;
use zirbana_build::{Capture, Sources};
use zirbana_docker::{Docker, DockerError};
use zirbana_registry::PinnedImage;

use super::builders::{BuilderChoice, Engines};
use super::sources::BuildValues;
use crate::state::release::{BuildInputs, Release};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum Origin<'plan> {
    Promoted(&'plan Release),
    Release(&'plan Release),
    Reviewed(&'plan BuildInputs),
    Source,
    Unreviewed,
}

pub(crate) struct ImageRequest<'plan> {
    pub app: &'plan App,
    pub origin: Origin<'plan>,
    pub machines: Vec<&'plan Name>,
    pub(super) platforms: Result<NEVec<Platform>, Deferral>,
}

impl<'plan> ImageRequest<'plan> {
    pub(crate) fn new(app: &'plan App, origin: Origin<'plan>, machines: Vec<&'plan Name>, engines: &Engines<'_>) -> Self {
        let platform = |machine: &&Name| engines.platform(machine).cloned().map_or_else(|| Either::Right(Name::clone(machine)), Either::Left);
        let (known, unread): (Vec<_>, BTreeSet<_>) = machines.iter().partition_map(platform);
        let platforms = match NEVec::try_from_vec(known) {
            _ if matches!(origin, Origin::Unreviewed) => Err(Deferral::Review),
            _ if !unread.is_empty() => Err(Deferral::Platform(unread)),
            known => known.ok_or(Deferral::Cluster),
        };
        Self { app, origin, machines, platforms }
    }
}

// --- [RELEASED_IMAGES]

#[derive(Debug, Clone)]
pub(crate) struct Supply {
    pub image: PinnedImage,
    pub holder: Option<Holder>,
}

#[derive(Debug, Clone)]
pub(crate) struct Holder {
    pub machine: Name,
    pub docker: Docker,
    pub name: String,
}

impl Supply {
    pub(crate) async fn provide(&self, docker: &Docker, platform: &Platform) -> Result<PinnedImage, DockerError> {
        if let Some(holder) = &self.holder {
            docker.import_image(&holder.docker.export_image(&holder.name, &nev![platform.clone()]).await?, platform).await?;
        }
        Ok(self.image.clone())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub(crate) enum Unstored {
    #[display("the release used no registry")]
    WithoutRegistry,
    #[display("`{}/{}` does not hold it either", _0.registry(), _0.repository())]
    Absent(Reference),
    #[display("`{}/{}` holds it for {} alone", repository.registry(), repository.repository(), platforms.iter().format(", "))]
    OtherPlatforms { repository: Reference, platforms: BTreeSet<String> },
}

#[derive(Debug, Clone, thiserror::Error)]
#[error(
    "no machine that answers holds the image it was released with. {} had it, and {registry}. It is not built again, as {}. \
        Check out the released files and repeat, or run `apply` to release what the checkout has",
    machines.iter().format(", "),
    inputs.as_ref().map_or("the release does not say which files it was built from", |_| "the checkout has other files now")
)]
pub(crate) struct LostImage {
    pub(super) machines: BTreeSet<ComputeTarget>,
    pub(super) registry: Unstored,
    pub(super) inputs: Option<BuildInputs>,
}

impl LostImage {
    pub(super) fn require(&self, capture: &Digest) -> Result<(), DeploymentError> { self.inputs.as_ref().is_some_and(|inputs| inputs.capture == *capture).ok_or_else(|| self.clone().into()) }
}

impl From<LostImage> for DeploymentError {
    fn from(lost: LostImage) -> Self { Self::foreign(FailureClass::Refused, lost) }
}

// --- [ARTIFACTS]

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub(crate) enum Deferral {
    #[display("nobody has read the platforms of its cluster yet")]
    Cluster,
    #[display("no Docker answers that could read its project")]
    Docker,
    #[display("nobody has read its files yet")]
    Files,
    #[display("only a builder can say what `{_0}` in its Dockerfile is, and none answers. Start one, or name the image by its digest")]
    Input(String),
    #[display("nobody knows the platform of {} yet", _0.iter().format(", "))]
    Platform(BTreeSet<Name>),
    #[display("its reviewed plan left it open")]
    Review,
}

pub(crate) struct Artifact {
    pub supplies: BTreeMap<Name, Supply>,
    pub values: BuildValues,
    pub image: ImagePlan,
}

pub(crate) enum ImagePlan {
    Build { capture: Box<Capture>, sources: Result<Sources, Deferral>, former: Option<Sources>, choice: BuilderChoice },
    Copy(PinnedImage, BuildInputs),
    Finished(PinnedImage, BuildInputs),
    Open { waits_for: Deferral, lost: Option<LostImage> },
    Supplied(Option<BuildInputs>),
}

impl Artifact {
    pub(crate) fn inputs(&self) -> Option<BuildInputs> {
        match &self.image {
            ImagePlan::Build { capture, sources, .. } => Some(BuildInputs { capture: capture.digest(), sources: sources.as_ref().ok()?.clone() }),
            ImagePlan::Copy(_, inputs) | ImagePlan::Finished(_, inputs) => Some(inputs.clone()),
            ImagePlan::Open { .. } => None,
            ImagePlan::Supplied(inputs) => inputs.clone(),
        }
    }

    pub(crate) fn capture(&self) -> Option<Digest> { if let ImagePlan::Build { capture, .. } = &self.image { Some(capture.digest()) } else { Some(self.inputs()?.capture) } }

    pub(super) const fn lost(&self) -> Option<&LostImage> { if let ImagePlan::Open { lost, .. } = &self.image { lost.as_ref() } else { None } }
}
