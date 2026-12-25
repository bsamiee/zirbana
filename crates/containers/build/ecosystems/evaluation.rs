use std::collections::BTreeMap;

use bollard::models::{ContainerCreateBody, HostConfig};
use hmac_sha256::Hash;
use oci_spec::image::Platform;
use serde::Serialize;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::helpers::HelperContainer;
use zirbana_docker::{Docker, Namespace};
use zirbana_filesystem::Cache;
use zirbana_registry::{AuthConfig, PinnedImage};

use crate::ecosystems::{EcosystemError, in_repository};
use crate::errors::BuildError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Evaluation<'held> {
    pub image: &'held str,
    pub files: BTreeMap<&'held str, &'held [u8]>,
    pub folder: String,
    pub command: Vec<String>,
}

impl Evaluation<'_> {
    #[must_use]
    pub fn key(&self, platform: &Platform) -> String {
        let Self { image, files, folder, command } = self;
        digest(&(image, files.iter().map(|(&path, bytes)| (path, hex::encode(Hash::hash(bytes)))).collect::<BTreeMap<_, _>>(), folder, command, platform))
    }

    fn purpose(&self, platform: &Platform) -> String { digest(&(&self.folder, &self.command, platform)) }
}

#[derive(Debug)]
pub struct Evaluator {
    cache: Cache,
    namespace: Namespace,
    credentials: AuthConfig,
}

impl Evaluator {
    #[must_use]
    pub const fn new(cache: Cache, namespace: Namespace, credentials: AuthConfig) -> Self { Self { cache, namespace, credentials } }

    pub async fn run(&self, docker: &Docker, platform: &Platform, evaluation: Evaluation<'_>) -> Result<Vec<u8>, BuildError> {
        self.cache.get_or_insert(&evaluation.key(platform), &evaluation.purpose(platform), async || self.evaluate(docker, platform, evaluation).await).await
    }

    async fn evaluate(&self, docker: &Docker, platform: &Platform, Evaluation { image, files, folder, command }: Evaluation<'_>) -> Result<Vec<u8>, BuildError> {
        let invocation = shlex::try_join(command.iter().map(String::as_str)).map_err(EcosystemError::from)?;
        let image = PinnedImage::parse(image)?.with_credentials(&self.credentials).await?;
        let body = ContainerCreateBody {
            image: Some(docker.acquire(&image, Some(platform)).await?.id.to_string()),
            working_dir: Some(folder),
            host_config: Some(HostConfig { network_mode: Some("none".to_owned()), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let evaluated = HelperContainer::start(docker, &self.namespace, body, Some(platform)).await?.scoped(async |container| {
            let uploads = files.into_iter().map(|(path, content)| Upload { path: in_repository(path), bytes: content.to_vec().into(), mode: 0o644, .. });
            docker.upload(container.id(), &uploads.collect::<Vec<_>>()).await?;
            container.run(command, Limits { .. }).await?.success(container.id(), invocation)
        });
        Ok(evaluated.await?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "Text under keys a map holds once is canonical JSON: `serde_jcs` refuses a number it cannot write and a repeated key alone")]
fn digest(stated: &impl Serialize) -> String { hex::encode(Hash::hash(&serde_jcs::to_vec(stated).expect("canonical JSON of text"))) }
