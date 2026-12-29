use core::{pin::pin, time::Duration};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::OnceLock,
};

use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig};
use futures::{TryStreamExt, stream};
use itertools::Itertools;
use oci_spec::image::{Arch, Digest, Os, Platform};
use secrecy::{ExposeSecret, SecretString};
use tokio::time::timeout;
use zirbana_docker::{Docker, DockerError, Namespace, containers::exec::Limits, containers::files::Upload, containers::temporary};
use zirbana_filesystem::Cache;
use zirbana_registry::{PinnedImage, platforms, sha256};
use zirbana_terminal::process::{CommandOutput, ExitStatus};

use crate::ecosystems::{Application, EcosystemError, VariableName, in_repository, install_packages};
use crate::errors::{BuildError, Redaction};
use crate::{image::identity, source::WorkingTree};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Evaluation<'held> {
    pub image: &'held PinnedImage,
    pub files: BTreeMap<&'held str, &'held [u8]>,
    pub folder: String,
    pub command: Vec<String>,
    pub network: bool = false,
    pub secrets: &'held BTreeSet<VariableName> = &BTreeSet::new(),
    pub packages: &'held BTreeSet<String> = &BTreeSet::new(),
}

impl Evaluation<'_> {
    #[must_use]
    pub fn key(&self, platform: &Platform) -> Digest {
        let Self { image, files, folder, command, network, secrets, packages } = self;
        identity(&(&image.reference, files.iter().map(|(path, bytes)| (path, sha256(bytes))).collect::<BTreeMap<_, _>>(), folder, command, network, platform, secrets, packages))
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
    pub async fn run(&self, docker: &Docker, platform: &Platform, evaluation: Evaluation<'_>, held: &BTreeMap<String, SecretString>) -> Result<Vec<u8>, BuildError> {
        let secrets = evaluation
            .secrets
            .iter()
            .map(|name| held.get::<str>(name.as_ref()).map(|value| (name, value.expose_secret())).ok_or_else(|| BuildError::Secret { name: name.clone() }))
            .collect::<Result<Vec<_>, _>>()?;
        match secrets.as_slice() {
            [] => {
                let key = evaluation.key(platform);
                let scope = evaluation.cache_scope(platform);
                self.cache.get_or_insert(key.digest(), scope.digest(), async || self.evaluate(docker, platform, evaluation, &[]).await).await
            }
            values => self.evaluate(docker, platform, evaluation, values).await,
        }
    }

    pub async fn retain(&self, working: &WorkingTree, applications: impl IntoIterator<Item = Application>) -> io::Result<()> {
        let targets = [Arch::Amd64, Arch::ARM64].map(|architecture| platforms::new(Os::Linux, architecture, None));
        let scopes = stream::iter(applications.into_iter().map(Ok)).try_filter_map(async |application| {
            let manifests = working.manifests().await.map_err(io::Error::other)?;
            let scope = OnceLock::new();
            let record_scope = async |evaluation: Evaluation<'_>| {
                scope.get_or_init(|| evaluation.secrets.is_empty().then(|| targets.each_ref().map(|platform| evaluation.cache_scope(platform).digest().to_owned())));
                Ok::<_, EcosystemError>(Vec::new())
            };
            drop(application.inputs(manifests, record_scope).await);
            Ok::<_, io::Error>(scope.into_inner().flatten())
        });
        self.cache.retain(scopes.try_collect::<Vec<_>>().await?.into_iter().flatten()).await
    }

    async fn evaluate(
        &self,
        docker: &Docker,
        platform: &Platform,
        Evaluation { image, files, folder, command, network, packages, .. }: Evaluation<'_>,
        secrets: &[(&VariableName, &str)],
    ) -> Result<Vec<u8>, BuildError> {
        const QUIET: Duration = Duration::from_secs(30);
        let invocation = shlex::try_join(command.iter().map(String::as_str)).map_err(EcosystemError::from)?;
        let packages = install_packages(packages)?.map(|install| format!("{{ {install}; }} >&2 </dev/null || exit $?"));
        let exporting = secrets.iter().map(|(name, value)| Ok(format!("export {name}={}", shlex::try_quote(value)?))).collect::<Result<Vec<_>, EcosystemError>>()?;
        let input = SecretString::from(packages.into_iter().chain(exporting).chain([format!("exec {invocation}\n")]).join("\n"));
        let body = ContainerCreateBody {
            image: Some(docker.acquire(image, Some(platform)).await?.id.to_string()),
            working_dir: Some(folder),
            host_config: Some(HostConfig { network_mode: (!network).then(|| "none".to_owned()), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let evaluated = temporary::Container::start(docker, &self.namespace, body, Some(platform)).await?.scoped(async |container| {
            let uploads = files.into_iter().map(|(path, content)| Upload { path: in_repository(path), bytes: content.to_vec().into(), mode: 0o644, .. });
            docker.upload(container.id(), &uploads.collect::<Vec<_>>()).await?;
            let interpreter = ExecConfig { cmd: Some(["sh", "-se"].map(str::to_owned).into()), ..ExecConfig::default() };
            let limits = Limits { within: self.within, bytes: usize::MAX, complete_stderr: !secrets.is_empty() };
            let mut reading = pin!(docker.capture(container.id(), interpreter, Some(input.expose_secret().as_bytes()), limits));
            let output = match timeout(QUIET, &mut reading).await {
                Ok(read) => read,
                Err(_) => {
                    tracing::warn!(image = image.reference, within = ?self.within, "still waiting for the project's own tool to read it");
                    reading.await
                }
            }?;
            let output = match (output.status, secrets) {
                (ExitStatus::Exited(0), _) | (_, []) => output,
                _ => {
                    let redaction = Redaction::new(secrets.iter().map(|(name, value)| (name.as_ref(), *value)));
                    let redact = |bytes| redaction.text(String::from_utf8_lossy_owned(bytes).into()).into_owned().into_bytes();
                    CommandOutput { stdout: redact(output.stdout), stderr: redact(output.stderr), ..output }
                }
            };
            output.success(|| invocation).map_err(DockerError::exited(container.id()))
        });
        evaluated.await.map_err(|failure| match failure {
            DockerError::TimedOut { .. } => BuildError::Unread { image: image.reference.clone(), within: self.within },
            failure => failure.into(),
        })
    }
}
