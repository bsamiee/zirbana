use core::iter;
use std::collections::BTreeMap;
use std::path::PathBuf;

use bollard::models::{ContainerCreateBody, HostConfig};
use hmac_sha256::Hash;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use oci_spec::image::Platform;
use validated::Validated;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::File;
use zirbana_docker::containers::temporary::Temporary;
use zirbana_docker::{Docker, Namespace, Project};
use zirbana_filesystem::Cache;
use zirbana_registry::{AuthConfig, PinnedImage, platforms};

use crate::ecosystems::{EcosystemError, REPOSITORY};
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
    #[expect(clippy::expect_used, reason = "Text under keys a map holds once is canonical JSON: `serde_jcs` refuses a number it cannot write and a repeated key alone")]
    pub fn key(&self, platform: &Platform) -> String {
        let Self { image, files, folder, command } = self;
        let files = files.iter().map(|(&path, bytes)| (path, hex::encode(Hash::hash(bytes)))).collect::<BTreeMap<_, _>>();
        hex::encode(Hash::hash(&serde_jcs::to_vec(&(image, files, folder, command, platform)).expect("canonical JSON of text")))
    }
}

#[derive(Debug)]
pub struct Evaluator {
    cache: Cache,
    namespace: Namespace,
    credentials: AuthConfig,
}

impl Evaluator {
    #[must_use]
    pub fn new(folder: PathBuf, namespace: Namespace) -> Self { Self { cache: Cache::new(folder), namespace, credentials: AuthConfig::default() } }

    #[must_use]
    pub fn with_credentials(self, credentials: AuthConfig) -> Self { Self { credentials, ..self } }

    pub async fn prune(&self, oldest: Timestamp) -> Result<usize, BuildError> { Ok(self.cache.prune(oldest).await?) }

    pub async fn run(&self, docker: &Docker, platform: &Platform, evaluation: Evaluation<'_>) -> Result<Vec<u8>, NEVec<BuildError>> {
        let key = evaluation.key(platform);
        self.cache.get_or_insert(&key, async || self.evaluate(docker, platform, evaluation).await.map_err(Failures)).await.map_err(|Failures(failures)| failures)
    }

    async fn evaluate(&self, docker: &Docker, platform: &Platform, Evaluation { image, files, folder, command }: Evaluation<'_>) -> Result<Vec<u8>, NEVec<BuildError>> {
        let invocation = shlex::try_join(command.iter().map(String::as_str)).map_err(EcosystemError::from)?;
        let image = PinnedImage::parse(image).map_err(BuildError::from)?.with_credentials(&self.credentials).await.map_err(BuildError::from)?;
        let id = docker.acquire(&image, Some(platform)).await.map_err(BuildError::from)?.id;
        let body = ContainerCreateBody {
            image: Some(id.to_string()),
            cmd: Some(command),
            working_dir: Some(folder),
            labels: Some(Project::helper(self.namespace.clone()).labels()),
            host_config: Some(HostConfig { network_mode: Some("none".to_owned()), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let container = Temporary::create(docker, body, Some(platforms::display(platform).to_string())).await.map_err(BuildError::from)?;
        let evaluated = async {
            let paths = files.into_iter().map(|(path, content)| (format!("{REPOSITORY}/{path}"), content)).collect::<Vec<_>>();
            docker.put_files(container.id(), "/", paths.iter().map(|(path, content)| File { path, content, mode: 0o644, .. })).await?;
            container.run(Limits { .. }).await?.success(container.id(), invocation)
        }
        .await;
        let closed = container.close().await;
        Validated::from(evaluated.map_err(BuildError::from)).map2(Validated::from(closed.map_err(BuildError::from)), |output, ()| output).ok()
    }
}

struct Failures(NEVec<BuildError>);

impl From<std::io::Error> for Failures {
    fn from(source: std::io::Error) -> Self { Self(BuildError::from(source).into()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn paired<'held>(image: &'held str, files: BTreeMap<&'held str, &'held [u8]>, folder: String, script: &str, arguments: impl IntoIterator<Item = String>) -> Evaluation<'held> {
    const PRELUDE: &str = r#"tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
emit() { printf '\0'; cat "$1"; }"#;
    let command = iter::chain(["sh".to_owned(), "-ec".to_owned(), format!("{PRELUDE}\n{script}"), "sh".to_owned()], arguments).collect();
    Evaluation { image, files, folder, command }
}

pub(super) fn decode_pair(bytes: &[u8]) -> (&[u8], Option<&[u8]>) {
    let mut outputs = bytes.splitn(2, |&byte| byte == 0);
    (outputs.next().unwrap_or_default(), outputs.next())
}
