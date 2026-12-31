use core::slice;

use futures::future;
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use tokio::io::duplex;
use zirbana_docker::{Daemon, Docker, DockerError};
use zirbana_registry::{Layout, PinnedImage, platforms};

use super::{all, collected, reference};
use crate::buildkit::{Build, Output, distinct};
use crate::definition::Capture;
use crate::errors::BuildError;

// --- [TYPES] ---------------------------------------------------------------------------

struct Engine<'build> {
    docker: &'build Docker,
    daemon: String,
    platform: Platform,
    image: Option<Digest>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Capture {
    pub(super) async fn build_for_engines(&self, name: &Reference, engines: &NEVec<&Docker>, build: &Build<'_>) -> Result<PinnedImage, BuildError> {
        let daemons = all(engines.iter().map(|docker| docker.daemon())).await?;
        let platforms = distinct(daemons.iter().map(|daemon| &daemon.platform));
        let target = reference(&self.digest(), name, &platforms, build.sources);
        let observing = engines.iter().zip(daemons).map(async |(&docker, Daemon { id, platform, .. })| {
            let platform = platforms::normalized(platform);
            let image = docker.image(&target.whole(), Some(&platform)).await?;
            Ok::<_, DockerError>(Engine { docker, daemon: id, platform, image: image.map(|image| image.id) })
        });
        let engines = all(observing).await?;

        let holders = engines.iter().filter_map(|engine| Some((engine.image.clone()?, engine))).into_group_map().into_iter();
        let holders = holders.filter(|(_, holders)| platforms.iter().all(|platform| holders.iter().any(|holder| holder.platform == *platform)));
        let (digest, supply) = match holders.filter_map(|(digest, holders)| Some((digest, NEVec::try_from_vec(holders)?))).max_by_key(|(_, holders)| holders.len()) {
            Some((digest, holders)) => (digest, Either::Left(holders)),
            None => self.supply(&target, &platforms, &engines, build).await?,
        };
        let is_lacking = |engine: &&Engine<'_>| supply.as_ref().left().is_none_or(|holders| !holders.iter().any(|holder| holder.daemon == engine.daemon));
        let lacking = engines.iter().filter(is_lacking).into_group_map_by(|engine| platforms::display(&engine.platform).to_string());
        let importing = lacking.into_values().filter_map(NEVec::try_from_vec).map(async |engines| {
            let platform = &engines.first().platform;
            let layout = match &supply {
                Either::Left(holders) => {
                    let holder = holders.iter().find(|holder| holder.platform == *platform).unwrap_or_else(|| holders.first());
                    holder.docker.export_image(&target.whole(), &NEVec::new(platform.clone())).await?
                }
                Either::Right(layout) => Layout::clone(layout),
            };
            all(engines.iter().map(|engine| engine.docker.import_image(&layout, platform))).await
        });
        all(importing).await?;
        Ok(PinnedImage::new(&target, digest))
    }

    async fn supply<'build>(
        &self,
        target: &Reference,
        platforms: &[Platform],
        engines: &'build [Engine<'build>],
        build: &Build<'_>,
    ) -> Result<(Digest, Either<NEVec<&'build Engine<'build>>, Box<Layout>>), BuildError> {
        const TRANSFER_BUFFER: usize = 1024 * 1024;
        let parts = collected(platforms.iter().map(|platform| self.builder(platform, build).map(|builder| (platform, builder))))?;
        let request = self.request(build).await?;
        if let [(platform, builder)] = parts.as_slice()
            && let Some(own) = engines.iter().find(|engine| builder.belongs_to(&engine.daemon))
        {
            return Ok((builder.image(&request, platform, Output::Engine(target)).await?, Either::Left(NEVec::new(own))));
        }
        let layouts = parts.iter().map(async |(platform, builder)| {
            let part = reference(&self.digest(), target, slice::from_ref(platform), build.sources);
            let (archive, content) = duplex(TRANSFER_BUFFER);
            let (built, layout) = future::join(builder.image(&request, platform, Output::Layout(&part, Box::new(archive))), Layout::read(content)).await;
            built.and(layout.map_err(BuildError::from))
        });
        let layout = match <[_; 1]>::try_from(all(layouts).await?) {
            Ok([layout]) => layout,
            Err(layouts) => Layout::join(layouts, Some(target)).await?.annotated(build.annotations(self)).await?,
        };
        Ok((layout.digest().clone(), Either::Right(Box::new(layout))))
    }
}
