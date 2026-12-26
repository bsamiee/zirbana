use core::{pin::pin, time::Duration};
use std::{collections::BTreeMap, io, sync::OnceLock};

use bollard::models::{ContainerCreateBody, HostConfig};
use futures::{StreamExt, stream};
use oci_spec::image::{Arch, Digest, Os, Platform};
use tokio::time::timeout;
use zirbana_docker::{Docker, DockerError, Namespace, containers::exec::Limits, containers::files::Upload, containers::helpers::HelperContainer};
use zirbana_filesystem::Cache;
use zirbana_registry::{PinnedImage, platforms, sha256};

use crate::ecosystems::{Application, EcosystemError, in_repository};
use crate::{errors::BuildError, image::identity, source::WorkingTree};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Evaluation<'held> {
    pub image: &'held PinnedImage,
    pub files: BTreeMap<&'held str, &'held [u8]>,
    pub folder: String,
    pub command: Vec<String>,
    pub network: bool = false,
}

impl Evaluation<'_> {
    #[must_use]
    pub fn key(&self, platform: &Platform) -> Digest {
        let Self { image, files, folder, command, network } = self;
        identity(&(&image.reference, files.iter().map(|(path, bytes)| (path, sha256(bytes))).collect::<BTreeMap<_, _>>(), folder, command, network, platform))
    }

    fn cache_scope(&self, platform: &Platform) -> Digest { identity(&(&self.folder, &self.command, platform)) }
}

#[derive(Debug)]
pub struct Evaluator {
    pub cache: Cache,
    pub namespace: Namespace,
    pub within: Duration = Duration::from_mins(10),
}

impl Evaluator {
    pub async fn run(&self, docker: &Docker, platform: &Platform, evaluation: Evaluation<'_>) -> Result<Vec<u8>, BuildError> {
        self.cache.get_or_insert(evaluation.key(platform).digest(), evaluation.cache_scope(platform).digest(), async || self.evaluate(docker, platform, evaluation).await).await
    }

    pub async fn retain(&self, working: &WorkingTree, applications: impl IntoIterator<Item = Application>) -> io::Result<()> {
        let targets = [Arch::Amd64, Arch::ARM64].map(|architecture| platforms::new(Os::Linux, architecture, None));
        let scopes = stream::iter(applications).filter_map(async |application| {
            let scope = OnceLock::new();
            let record_scope = async |evaluation: Evaluation<'_>| {
                scope.get_or_init(|| targets.each_ref().map(|platform| evaluation.cache_scope(platform).digest().to_owned()));
                Ok::<_, EcosystemError>(Vec::new())
            };
            drop(application.inputs(working.manifests().await.ok()?, record_scope).await);
            scope.into_inner()
        });
        self.cache.retain(scopes.collect::<Vec<_>>().await.into_iter().flatten()).await
    }

    async fn evaluate(&self, docker: &Docker, platform: &Platform, Evaluation { image, files, folder, command, network }: Evaluation<'_>) -> Result<Vec<u8>, BuildError> {
        const QUIET: Duration = Duration::from_secs(30);
        let invocation = shlex::try_join(command.iter().map(String::as_str)).map_err(EcosystemError::from)?;
        let body = ContainerCreateBody {
            image: Some(docker.acquire(image, Some(platform)).await?.id.to_string()),
            working_dir: Some(folder),
            host_config: Some(HostConfig { network_mode: (!network).then(|| "none".to_owned()), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let evaluated = HelperContainer::start(docker, &self.namespace, body, Some(platform)).await?.scoped(async |container| {
            let uploads = files.into_iter().map(|(path, content)| Upload { path: in_repository(path), bytes: content.to_vec().into(), mode: 0o644, .. });
            docker.upload(container.id(), &uploads.collect::<Vec<_>>()).await?;
            let mut reading = pin!(container.run(command, Limits { within: self.within, bytes: usize::MAX }));
            let read = match timeout(QUIET, &mut reading).await {
                Ok(read) => read,
                Err(_) => {
                    tracing::warn!(image = image.reference, within = ?self.within, "still waiting for the project's own tool to read it");
                    reading.await
                }
            };
            read?.success(|| invocation).map_err(DockerError::exited(container.id()))
        });
        evaluated.await.map_err(|failure| match failure {
            DockerError::TimedOut { .. } => BuildError::Unread { image: image.reference.clone(), within: self.within },
            failure => failure.into(),
        })
    }
}
