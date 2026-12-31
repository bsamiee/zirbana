use core::{num::NonZero, pin::pin, time::Duration};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, ErrorKind},
};

use bollard::models::ContainerCreateBody;
use itertools::Itertools;
use oci_spec::image::Platform;
use secrecy::{ExposeSecret, SecretSlice, SecretString};
use serde_json::Deserializer;
use tokio::time::timeout;
use zirbana_docker::{Docker, DockerError, Namespace, Project, containers::files::Upload, containers::temporary};
use zirbana_filesystem::Cache;
use zirbana_registry::Client;
use zirbana_terminal::process::{CommandOutput, ExitStatus};

use crate::definition::Capture;
use crate::dockerfile::identity;
use crate::ecosystems::{Ecosystem, EcosystemError, Evaluation, in_repository, install_packages, recipe::Purpose};
use crate::errors::BuildError;
use crate::secrets::Secrets;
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
        let secrets = Secrets::select(evaluation.secrets.iter().copied(), values)?;
        let cached = evaluation.secrets.is_empty().then(|| (evaluation.key(platform), identity(&evaluation.subject)));
        let evaluate = async || self.evaluate(docker, platform, evaluation, &secrets).await;
        match cached {
            Some((key, scope)) => self.cache.get_or_insert(key.digest(), scope.digest(), evaluate).await,
            None => evaluate().await,
        }
    }

    pub async fn paths(&self, docker: &Docker, platform: &Platform, registry: &Client, app: &str, capture: &Capture) -> Result<BTreeSet<String>, BuildError> {
        let key = identity(&(env!("CARGO_PKG_VERSION"), &capture.definition, platform));
        let ask = async || Ok::<_, BuildError>(serde_json::to_vec(&capture.paths(docker, platform, registry).await?).map_err(io::Error::from)?);
        let answer = self.cache.get_or_insert(key.digest(), identity(&app).digest(), ask).await?;
        Ok(serde_path_to_error::deserialize(&mut Deserializer::from_slice(&answer)).map_err(|source| io::Error::new(ErrorKind::InvalidData, source))?)
    }

    pub async fn retain(&self, projects: impl IntoIterator<Item = Ecosystem>, dockerfiles: impl IntoIterator<Item: AsRef<str>>) -> io::Result<()> {
        let readings = projects.into_iter().cartesian_product(Purpose::ALL).map(|(project, purpose)| identity(&project.subject(purpose)));
        let answers = dockerfiles.into_iter().map(|app| identity(&app.as_ref()));
        self.cache.retain(readings.chain(answers).map(|scope| scope.digest().to_owned())).await
    }

    async fn evaluate(
        &self,
        docker: &Docker,
        platform: &Platform,
        Evaluation { image, files, folder, command, packages, secrets: names, .. }: Evaluation<'_>,
        secrets: &Secrets,
    ) -> Result<Vec<u8>, BuildError> {
        const QUIET: Duration = Duration::from_secs(30);
        let invocation = shlex::try_join(command.iter().map(String::as_str)).map_err(EcosystemError::from)?;
        let packages = install_packages(packages)?.map(|install| format!("{{ {install}; }} >&2 </dev/null || exit $?"));
        let exporting = secrets.variables(names)?.into_iter().map(|(name, value)| Ok(format!("export {name}={}", shlex::try_quote(value)?))).collect::<Result<Vec<_>, EcosystemError>>()?;
        let input = SecretString::from(packages.into_iter().chain(exporting).chain([format!("exec {invocation}\n")]).join("\n"));
        let body = ContainerCreateBody { image: Some(docker.acquire(image, Some(platform)).await?.id.to_string()), working_dir: Some(folder), ..ContainerCreateBody::default() };
        let evaluated = temporary::Container::start(&docker.project(&Project::helper(self.namespace.clone()), NonZero::<usize>::MIN), body, Some(platform)).await?.scoped(async |container| {
            let uploads = files.into_iter().map(|(path, content)| Upload { path: in_repository(path), bytes: content.to_vec().into(), mode: 0o644, .. });
            docker.upload(container.id(), &uploads.collect::<Vec<_>>()).await?;
            let mut reading = pin!(container.commands().with_input(input.expose_secret().as_bytes()).within(self.within).run(["sh", "-se"]));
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
            output.success(invocation).map_err(DockerError::exited(container.id()))
        });
        evaluated.await.map_err(|failure| match failure {
            DockerError::TimedOut { .. } => BuildError::Unread { image: image.reference.whole(), within: self.within },
            failure => failure.into(),
        })
    }
}
