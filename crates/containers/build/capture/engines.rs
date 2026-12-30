use futures::future;
use itertools::Itertools;
use nonempty_collections::{NEVec, NonEmptyIterator};
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use tokio::io::duplex;
use zirbana_docker::{Docker, DockerError};
use zirbana_registry::{Layout, PinnedImage, platforms};

use super::{Capture, all, collected, distinct};
use crate::buildkit::{Build, Output};
use crate::errors::BuildError;

// --- [TYPES] ---------------------------------------------------------------------------

struct Engine<'build> {
    docker: &'build Docker,
    daemon: String,
    platform: Platform,
    image: Option<Digest>,
}

enum Supply<'build> {
    Engines(Digest, NEVec<&'build Engine<'build>>),
    Layout(Layout),
}

impl<'build> Supply<'build> {
    fn held(engines: &'build [Engine<'build>], platforms: &NEVec<Platform>) -> Option<Self> {
        let holders = engines.iter().filter_map(|engine| Some((engine.image.clone()?, engine))).into_group_map().into_iter();
        let complete = holders.filter(|(_, holders)| platforms.iter().all(|platform| holders.iter().any(|holder| holder.platform == *platform)));
        let (digest, holders) = complete.max_by_key(|(_, holders)| holders.len())?;
        Some(Self::Engines(digest, NEVec::try_from_vec(holders)?))
    }

    const fn digest(&self) -> &Digest {
        match self {
            Self::Engines(digest, _) => digest,
            Self::Layout(layout) => layout.digest(),
        }
    }

    fn reaches(&self, engine: &Engine<'_>) -> bool {
        match self {
            Self::Engines(_, holders) => holders.iter().any(|holder| holder.daemon == engine.daemon),
            Self::Layout(_) => false,
        }
    }

    async fn layout(&self, name: &Reference, platform: &Platform) -> Result<Layout, DockerError> {
        match self {
            Self::Engines(_, holders) => {
                let holder = holders.iter().find(|holder| holder.platform == *platform).unwrap_or_else(|| holders.first());
                holder.docker.export_image(&name.whole(), &NEVec::new(platform.clone())).await
            }
            Self::Layout(layout) => Ok(layout.clone()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Capture {
    pub(super) async fn build_for_engines(&self, name: &Reference, engines: &NEVec<(&Docker, &Platform)>, build: &Build<'_>) -> Result<PinnedImage, NEVec<BuildError>> {
        let platforms = distinct(&engines.nonempty_iter().map(|&(_, platform)| platform.clone()).collect());
        let target = self.reference(name, &platforms, build.sources);
        let observing = engines.iter().map(async |&(docker, platform)| {
            let (daemon, image) = future::join(docker.daemon(), docker.image(&target.whole(), Some(platform))).await;
            let (daemon, image) = (daemon?, image?);
            Ok::<_, DockerError>(Engine { docker, daemon: daemon.id, platform: platforms::normalized(platform.clone()), image: image.map(|image| image.id) })
        });
        let engines = all(observing).await?;

        let supply = match Supply::held(&engines, &platforms) {
            Some(supply) => supply,
            None => self.supply(&target, &platforms, &engines, build).await?,
        };
        let lacking = engines.iter().filter(|engine| !supply.reaches(engine)).into_group_map_by(|engine| platforms::display(&engine.platform).to_string());
        let exporting = lacking.into_values().filter_map(NEVec::try_from_vec).map(async |engines| supply.layout(&target, &engines.first().platform).await.map(|layout| (layout, engines)));
        let layouts = all(exporting).await?;
        all(layouts.iter().flat_map(|(layout, engines)| engines.iter().map(move |engine| engine.docker.import_image(layout, &engine.platform)))).await?;
        Ok(PinnedImage::new(&target, supply.digest().clone()))
    }

    async fn supply<'build>(&self, target: &Reference, platforms: &NEVec<Platform>, engines: &'build [Engine<'build>], build: &Build<'_>) -> Result<Supply<'build>, NEVec<BuildError>> {
        const TRANSFER_BUFFER: usize = 1024 * 1024;
        let parts = collected(platforms.iter().map(|platform| self.builder(platform, build).map(|builder| (platform, builder))))?;
        let request = self.request(build).await?;
        if let [(platform, builder)] = parts.as_slice()
            && let Some(own) = engines.iter().find(|engine| builder.belongs_to(&engine.daemon))
        {
            return Ok(Supply::Engines(builder.image(&request, platform, Output::Engine(target)).await?, NEVec::new(own)));
        }
        let layouts = parts.iter().map(async |(platform, builder)| {
            let part = self.reference(target, &NEVec::new((*platform).clone()), build.sources);
            let (archive, content) = duplex(TRANSFER_BUFFER);
            let (built, layout) = future::join(builder.image(&request, platform, Output::Layout(&part, Box::new(archive))), Layout::read(content)).await;
            built.and(layout.map_err(BuildError::from))
        });
        match <[_; 1]>::try_from(all(layouts).await?) {
            Ok([layout]) => Ok(Supply::Layout(layout)),
            Err(layouts) => {
                let joined = Layout::join(layouts, Some(target)).and_then(|layout| layout.annotated(build.annotations(&self.definition)));
                Ok(Supply::Layout(joined.map_err(BuildError::from)?))
            }
        }
    }
}
