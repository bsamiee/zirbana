use core::{pin::pin, time::Duration};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig};
use itertools::Itertools;
use oci_spec::image::{Arch, Os, Platform};
use secrecy::{ExposeSecret, SecretSlice, SecretString};
use tokio::time::timeout;
use zirbana_docker::{Docker, DockerError, Namespace, containers::exec::Limits, containers::files::Upload, containers::temporary};
use zirbana_filesystem::Cache;
use zirbana_registry::platforms;
use zirbana_terminal::process::{CommandOutput, ExitStatus};

use crate::ecosystems::{Application, EcosystemError, Evaluation, in_repository, install_packages, recipe::Purpose};
use crate::errors::BuildError;
use crate::secrets::Secrets;
use crate::source::WorkingTree;
use crate::variables::VariableName;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Evaluator {
    pub cache: Cache,
    pub namespace: Namespace,
    pub within: Duration = Duration::from_mins(10),
}

impl Evaluator {
    pub async fn run(&self, docker: &Docker, platform: &Platform, evaluation: Evaluation<'_>, values: &BTreeMap<VariableName, SecretSlice<u8>>) -> Result<Vec<u8>, BuildError> {
        let secrets = Secrets::select(evaluation.secrets, values)?;
        let cached = evaluation.secrets.is_empty().then(|| (evaluation.key(platform), evaluation.scope(platform)));
        let evaluate = async || self.evaluate(docker, platform, evaluation, &secrets).await;
        match cached {
            Some((key, scope)) => self.cache.get_or_insert(key.digest(), scope.digest(), evaluate).await,
            None => evaluate().await,
        }
    }

    pub async fn retain(&self, working: &WorkingTree, applications: impl IntoIterator<Item = Application>) -> io::Result<()> {
        let targets = [Arch::Amd64, Arch::ARM64].map(|architecture| platforms::new(Os::Linux, architecture, None));
        let manifests = working.manifests().await.map_err(io::Error::other)?;
        let scopes = applications.into_iter().cartesian_product(Purpose::ALL).filter_map(|(application, purpose)| {
            let evaluation = application.evaluation(purpose, manifests).filter(|evaluation| evaluation.secrets.is_empty())?;
            Some(targets.each_ref().map(|platform| evaluation.scope(platform).digest().to_owned()))
        });
        self.cache.retain(scopes.collect::<BTreeSet<_>>().into_iter().flatten()).await
    }

    async fn evaluate(
        &self,
        docker: &Docker,
        platform: &Platform,
        Evaluation { image, files, folder, command, network, packages, secrets: names }: Evaluation<'_>,
        secrets: &Secrets,
    ) -> Result<Vec<u8>, BuildError> {
        const QUIET: Duration = Duration::from_secs(30);
        let invocation = shlex::try_join(command.iter().map(String::as_str)).map_err(EcosystemError::from)?;
        let packages = install_packages(packages)?.map(|install| format!("{{ {install}; }} >&2 </dev/null || exit $?"));
        let exporting = secrets.variables(names)?.into_iter().map(|(name, value)| Ok(format!("export {name}={}", shlex::try_quote(value)?))).collect::<Result<Vec<_>, EcosystemError>>()?;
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
            let limits = Limits { within: self.within, bytes: usize::MAX, complete_stderr: !names.is_empty() };
            let mut reading = pin!(docker.capture(container.id(), interpreter, Some(input.expose_secret().as_bytes()), limits));
            let output = match timeout(QUIET, &mut reading).await {
                Ok(read) => read,
                Err(_) => {
                    tracing::warn!(image = %image.reference, within = ?self.within, "still waiting for the project's own tool to read it");
                    reading.await
                }
            }?;
            let output = match output {
                CommandOutput { status: ExitStatus::Exited(0), .. } => output,
                CommandOutput { status, stdout, stderr } => {
                    let mask = secrets.mask();
                    CommandOutput { status, stdout: mask.bytes(&stdout), stderr: mask.bytes(&stderr) }
                }
            };
            output.success(|| invocation).map_err(DockerError::exited(container.id()))
        });
        evaluated.await.map_err(|failure| match failure {
            DockerError::TimedOut { .. } => BuildError::Unread { image: image.reference.whole(), within: self.within },
            failure => failure.into(),
        })
    }
}
