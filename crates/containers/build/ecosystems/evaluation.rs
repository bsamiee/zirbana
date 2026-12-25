use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::sync::OnceLock;

use bollard::models::{ContainerCreateBody, HostConfig};
use futures::{StreamExt, stream};
use oci_spec::image::{Arch, Digest, Os, Platform};
use serde::Serialize;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::helpers::HelperContainer;
use zirbana_docker::{Docker, Namespace};
use zirbana_filesystem::Cache;
use zirbana_registry::{Client, PinnedImage, canonical_digest, platforms, sha256};

use crate::ecosystems::{Application, EcosystemError, in_repository};
use crate::errors::BuildError;
use crate::source::WorkingTree;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Evaluation<'held> {
    pub image: &'held str,
    pub files: BTreeMap<&'held str, &'held [u8]>,
    pub folder: String,
    pub command: Vec<String>,
    pub network: bool = false,
}

impl Evaluation<'_> {
    #[must_use]
    pub fn key(&self, platform: &Platform) -> Digest {
        let Self { image, files, folder, command, network } = self;
        stated(&(image, files.iter().map(|(path, bytes)| (path, sha256(bytes))).collect::<BTreeMap<_, _>>(), folder, command, network, platform))
    }

    fn purpose(&self, platform: &Platform) -> Digest { stated(&(&self.folder, &self.command, platform)) }
}

#[derive(Debug)]
pub struct Evaluator {
    cache: Cache,
    namespace: Namespace,
    registry: Client,
}

impl Evaluator {
    #[must_use]
    pub const fn new(cache: Cache, namespace: Namespace, registry: Client) -> Self { Self { cache, namespace, registry } }

    pub async fn run(&self, docker: &Docker, platform: &Platform, evaluation: Evaluation<'_>) -> Result<Vec<u8>, BuildError> {
        self.cache.get_or_insert(evaluation.key(platform).digest(), evaluation.purpose(platform).digest(), async || self.evaluate(docker, platform, evaluation).await).await
    }

    pub async fn retain(&self, working: &WorkingTree, applications: impl IntoIterator<Item = Application>) -> io::Result<()> {
        let targets = [Arch::Amd64, Arch::ARM64].map(|architecture| platforms::new(Os::Linux, architecture, None));
        let purposes = stream::iter(applications).filter_map(async |application| {
            let asked = OnceLock::new();
            let ask = async |evaluation: Evaluation<'_>| {
                asked.get_or_init(|| targets.each_ref().map(|platform| evaluation.purpose(platform).digest().to_owned()));
                Ok::<_, EcosystemError>(Vec::new())
            };
            drop(application.inputs(working.manifests().await.ok()?, ask).await);
            asked.into_inner()
        });
        self.cache.retain(purposes.collect::<Vec<_>>().await.into_iter().flatten()).await
    }

    async fn evaluate(&self, docker: &Docker, platform: &Platform, Evaluation { image, files, folder, command, network }: Evaluation<'_>) -> Result<Vec<u8>, BuildError> {
        let invocation = shlex::try_join(command.iter().map(String::as_str)).map_err(EcosystemError::from)?;
        let image = self.registry.authorize(PinnedImage::parse(image)?).await?;
        let body = ContainerCreateBody {
            image: Some(docker.acquire(&image, Some(platform)).await?.id.to_string()),
            working_dir: Some(folder),
            host_config: Some(HostConfig { network_mode: (!network).then(|| "none".to_owned()), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let evaluated = HelperContainer::start(docker, &self.namespace, body, Some(platform)).await?.scoped(async |container| {
            let uploads = files.into_iter().map(|(path, content)| Upload { path: in_repository(path), bytes: content.to_vec().into(), mode: 0o644, .. });
            docker.upload(container.id(), &uploads.collect::<Vec<_>>()).await?;
            container.run(command, Limits { within: Duration::MAX, bytes: usize::MAX }).await?.success(container.id(), invocation)
        });
        Ok(evaluated.await?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "An evaluation holds text, digests and maps of text, which canonical JSON always writes")]
fn stated(inputs: &impl Serialize) -> Digest { canonical_digest(inputs).expect("canonical JSON of an evaluation") }
