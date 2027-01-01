use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use oci_spec::image::{Digest, Platform};
use zirbana::app::App;
use zirbana::names::Name;
use zirbana_build::{Capture, Sources};
use zirbana_docker::{Docker, DockerError};
use zirbana_registry::PinnedImage;

use super::builders::{BuilderChoice, Engines};
use super::sources::BuildValues;
use crate::DeploymentError;
use crate::state::release::{BuildInputs, Release};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, Copy)]
pub(crate) enum ImageOrigin<'plan> {
    Promoted(&'plan Release),
    Release(&'plan Release),
    Reviewed(Option<&'plan BuildInputs>),
    Source,
}

pub(crate) struct ImageRequest<'plan> {
    pub app: &'plan App,
    pub origin: ImageOrigin<'plan>,
    pub machines: Vec<&'plan Name>,
    pub(super) platforms: Result<NEVec<Platform>, Cow<'static, str>>,
}

impl<'plan> ImageRequest<'plan> {
    pub(crate) fn new(app: &'plan App, origin: ImageOrigin<'plan>, machines: Vec<&'plan Name>, engines: &Engines<'_>) -> Self {
        let (known, unread): (Vec<_>, BTreeSet<_>) = machines.iter().map(|&machine| engines.platform(machine).cloned().ok_or_else(|| machine.clone())).partition_result();
        let platforms = match origin {
            ImageOrigin::Reviewed(None) => Err("its reviewed plan left it open".into()),
            _ if !unread.is_empty() => Err(format!("nobody knows the platform of {} yet", unread.iter().format(", ")).into()),
            _ => NEVec::try_from_vec(known).ok_or("nobody has read the platforms of its cluster yet".into()),
        };
        Self { app, origin, machines, platforms }
    }

    pub(super) fn rebuilding(&self, error: DeploymentError) -> DeploymentError {
        match self.origin {
            ImageOrigin::Release(_) => error.during("build the image of its release again, as nobody holds it any more"),
            ImageOrigin::Promoted(_) | ImageOrigin::Reviewed(_) | ImageOrigin::Source => error,
        }
    }
}

// --- [RELEASED_IMAGES]

#[derive(Debug, Clone)]
pub(crate) struct Supply {
    pub image: PinnedImage,
    pub holder: Option<Holder>,
}

impl Supply {
    pub(crate) async fn provide(&self, docker: &Docker, platform: &Platform) -> Result<PinnedImage, DockerError> {
        if let Some(holder) = &self.holder {
            docker.import_image(&holder.docker.export_image(&holder.name, &nev![platform.clone()]).await?, platform).await?;
        }
        Ok(self.image.clone())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Holder {
    pub machine: Name,
    pub docker: Docker,
    pub name: String,
}

pub(crate) struct LostImage {
    pub(super) inputs: BuildInputs,
    pub(super) refusal: DeploymentError,
}

impl LostImage {
    pub(super) fn require(&self, capture: &Digest) -> Result<&Sources, DeploymentError> { (self.inputs.capture == *capture).then_some(&self.inputs.sources).ok_or_else(|| self.refusal.clone()) }
}

// --- [PLANS]

pub(crate) struct Artifact {
    pub supplies: BTreeMap<Name, Supply>,
    pub values: BuildValues,
    pub image: ImagePlan,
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
}

pub(crate) enum ImagePlan {
    Build { capture: Box<Capture>, sources: Result<Sources, Cow<'static, str>>, former: Option<Sources>, choice: BuilderChoice },
    Copy(PinnedImage, BuildInputs),
    Finished(PinnedImage, BuildInputs),
    Open { waits_for: Cow<'static, str>, lost: Option<LostImage> },
    Supplied(Option<BuildInputs>),
}
