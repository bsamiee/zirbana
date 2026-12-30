use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::nev;
use oci_spec::image::{Digest, Platform};
use zirbana::names::Name;
use zirbana::reference::{ComputeTarget, Id, Kind};
use zirbana::registry::ImageRepository;
use zirbana_build::{Capture, Sources};
use zirbana_docker::{Docker, DockerError};
use zirbana_registry::PinnedImage;

use super::builders::BuilderChoice;
use crate::state::release::{BuildInputs, Release};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum Origin<'plan> {
    Lost(&'plan LostRelease),
    Promoted(&'plan Release),
    Release(&'plan Release),
    Reviewed(&'plan BuildInputs),
    Source,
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
    pub(super) async fn provide(&self, docker: &Docker, platform: &Platform) -> Result<PinnedImage, DockerError> {
        if let Some(holder) = &self.holder {
            docker.import_image(&holder.docker.export_image(&holder.name, &nev![platform.clone()]).await?, platform).await?;
        }
        Ok(self.image.clone())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub(super) enum Unstored {
    #[display("the release used no registry")]
    WithoutRegistry,
    #[display("`{_0}` does not hold it either")]
    Absent(ImageRepository),
    #[display("`{repository}` holds it for {} alone", platforms.iter().format(", "))]
    OtherPlatforms { repository: ImageRepository, platforms: BTreeSet<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub(super) enum Mismatch {
    #[display("the checkout has other files now")]
    Changed,
    #[display("the release does not say which files it was built from")]
    Unrecorded,
}

#[derive(Debug, Clone, thiserror::Error)]
#[error(
    "no machine that answers holds the image it was released with. {} had it, and {registry}. It is not built again, as {mismatch}. \
        Check out the released files and repeat, or run `apply` to release what the checkout has",
    machines.iter().format(", ")
)]
pub(crate) struct LostImage {
    pub(super) machines: BTreeSet<ComputeTarget>,
    pub(super) registry: Unstored,
    pub(super) mismatch: Mismatch,
}

impl From<LostImage> for DeploymentError {
    fn from(lost: LostImage) -> Self { Self::foreign(FailureClass::Refused, lost) }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ServingImage<'plan> {
    pub inputs: &'plan BuildInputs,
    pub images: Option<&'plan BTreeMap<Name, Supply>>,
}

#[derive(Debug, Clone)]
pub(crate) struct LostRelease {
    pub held: BTreeMap<Name, Supply>,
    pub inputs: BuildInputs,
    pub image: LostImage,
}

impl LostRelease {
    pub(super) fn require(&self, capture: &Digest) -> Result<(), DeploymentError> {
        if self.inputs.capture == *capture { Ok(()) } else { Err(LostImage { mismatch: Mismatch::Changed, ..self.image.clone() }.into()) }
    }
}

// --- [ARTIFACTS]

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub(crate) enum Deferral {
    #[display("nobody has read the platforms of its cluster yet")]
    Cluster,
    #[display("no Docker answers that could read its project")]
    Docker,
    #[display("nobody knows the platform of {} yet", _0.iter().format(", "))]
    Platform(BTreeSet<Name>),
    #[display("its reviewed plan left it open")]
    Review,
}

pub(crate) enum Artifact {
    Build { capture: Box<Capture>, sources: Option<Sources>, former: Option<Sources>, choice: BuilderChoice, lost: Option<LostRelease> },
    Copy { from: PinnedImage, inputs: BuildInputs },
    Image { image: PinnedImage, inputs: BuildInputs, lost: Option<LostRelease> },
    Open { waits_for: Deferral, pools: BTreeSet<Id<{ Kind::MachinePool }>>, lost: Option<LostRelease> },
    Transfer { images: BTreeMap<Name, Supply>, inputs: Option<BuildInputs> },
}

impl Artifact {
    pub(super) fn build(capture: Box<Capture>, sources: Option<Sources>, former: Option<Sources>) -> Self { Self::Build { capture, sources, former, choice: BuilderChoice::default(), lost: None } }

    pub(super) const fn finished(image: PinnedImage, inputs: BuildInputs) -> Self { Self::Image { image, inputs, lost: None } }

    pub(super) const fn open(waits_for: Deferral) -> Self { Self::Open { waits_for, pools: BTreeSet::new(), lost: None } }

    pub(super) fn completed(self, choice: BuilderChoice, lost: Option<LostRelease>) -> Self {
        match self {
            Self::Build { capture, sources, former, .. } => Self::Build { capture, sources, former, choice, lost },
            Self::Image { image, inputs, .. } => Self::Image { image, inputs, lost },
            Self::Open { waits_for, .. } => Self::Open { waits_for, pools: choice.pools, lost },
            settled @ (Self::Copy { .. } | Self::Transfer { .. }) => settled,
        }
    }

    // --- [INPUTS]

    pub(crate) fn capture(&self) -> Option<Digest> {
        match self {
            Self::Build { capture, .. } => Some(capture.digest()),
            Self::Copy { inputs, .. } | Self::Image { inputs, .. } => Some(inputs.capture.clone()),
            Self::Open { .. } => None,
            Self::Transfer { inputs, .. } => inputs.as_ref().map(|inputs| inputs.capture.clone()),
        }
    }

    pub(crate) fn inputs(&self) -> Option<BuildInputs> {
        match self {
            Self::Build { capture, sources, .. } => sources.clone().map(|sources| BuildInputs { capture: capture.digest(), sources }),
            Self::Copy { inputs, .. } | Self::Image { inputs, .. } => Some(inputs.clone()),
            Self::Open { .. } => None,
            Self::Transfer { inputs, .. } => inputs.clone(),
        }
    }

    // --- [PLACES]

    pub(crate) fn supply(&self, machine: &Name) -> Option<&Supply> {
        match self {
            Self::Build { lost, .. } | Self::Image { lost, .. } | Self::Open { lost, .. } => lost.as_ref()?.held.get(machine),
            Self::Copy { .. } => None,
            Self::Transfer { images, .. } => images.get(machine),
        }
    }

    pub(crate) fn pools(&self) -> impl Iterator<Item = &Id<{ Kind::MachinePool }>> {
        let pools = if let Self::Build { choice: BuilderChoice { pools, .. }, .. } | Self::Open { pools, .. } = self { Some(pools) } else { None };
        pools.into_iter().flatten()
    }
}
